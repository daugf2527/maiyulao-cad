impl Runtime {
    pub fn start(&mut self) -> State {
        self.next()
    }

    pub fn total_instructions(&self) -> u64 {
        self.total_instructions
    }

    pub fn heap_bytes_peak(&self) -> usize {
        self.heap.heap_bytes_peak()
    }

    pub fn gc_runs(&self) -> u64 {
        self.heap.gc_runs()
    }

    pub fn hot_lines_snapshot(&self, limit: usize) -> Vec<Value> {
        let mut hot: Vec<_> = self
            .line_instructions
            .iter()
            .flat_map(|(function, lines)| {
                lines.iter().map(move |(line, count)| {
                    json!({"function": function, "line": line, "instructions": count})
                })
            })
            .collect();
        hot.sort_by(|a, b| {
            b["instructions"]
                .as_u64()
                .cmp(&a["instructions"].as_u64())
                .then_with(|| a["function"].as_str().cmp(&b["function"].as_str()))
                .then_with(|| a["line"].as_u64().cmp(&b["line"].as_u64()))
        });
        hot.truncate(limit);
        hot
    }

    pub fn provide_library(&mut self, _library: &str, methods: BTreeMap<String, String>) -> State {
        self.resume_and_next(json!({"methods": methods}), false)
    }

    pub fn resume_and_next(&mut self, value: Value, failed: bool) -> State {
        match self.resume(value, failed) {
            Ok(()) => self.next(),
            Err(err) => {
                let message = format!("{err:#}");
                let (code, name) = if let Some(lim) = err.downcast_ref::<VmLimitError>() {
                    (lim.code, "RangeError")
                } else {
                    ("RESUME_ERROR", "Error")
                };
                let raw = json!({
                    "code": code,
                    "name": name,
                    "message": message
                });
                self.finished = true;
                self.error = Some(raw.clone());
                State::Failed(raw)
            }
        }
    }

    fn clear_scheduled_callbacks(&mut self) {
        self.microtasks.clear();
    }

    fn queue_microtask(&mut self, args: Vec<VmValue>) -> Result<VmValue> {
        let function = args.first().cloned().unwrap_or(VmValue::Undefined);
        ensure!(
            super::vm_eval::callable(&self.heap, &function),
            "TypeError: queueMicrotask callback must be a function"
        );
        let id = super::promise::ContinuationId(self.next_continuation);
        self.next_continuation = self
            .next_continuation
            .checked_add(1)
            .context("continuation id exhausted")?;
        self.microtasks.insert(
            id,
            Microtask {
                function,
                args: vec![],
                work_origin: self.work_site(),
            },
        );
        self.promises.enqueue(
            id,
            super::promise::Outcome::Fulfilled(VmValue::Undefined),
        );
        Ok(VmValue::Undefined)
    }

    fn start_callback(&mut self, callback: Microtask) -> Result<()> {
        let args = self.heap.allocate(HeapNode::Array(callback.args))?;
        let mut frame = Self::vm_frame(
            &self.program,
            &mut self.heap,
            self.module_env,
            "$$runCallback",
            vec![callback.function, VmValue::Reference(args)],
            None,
        )?;
        frame.task_callback = true;
        frame.work_origin = callback.work_origin;
        self.push_frame(frame);
        Ok(())
    }

    fn callback_roots(&self, roots: &mut Vec<VmValue>) {
        for callback in self.microtasks.values() {
            roots.push(callback.function.clone());
            roots.extend(callback.args.iter().cloned());
        }
    }

    /// Dispatch virtual calls already issued by JS while preserving serial effects.
    pub fn next_concurrent(&mut self) -> ConcurrentState {
        let state = self.next();
        if let State::Action(action) = state {
            let parallel_frame = |action: &Action| matches!(action.kind, ActionKind::Call { .. });
            let mut actions = Vec::new();
            if self.active_async_action.as_ref().is_some_and(|pending| parallel_frame(&pending.action)) {
                self.pending = None;
                if let Some(pending) = self.active_async_action.take() {
                    actions.push(pending.action.clone());
                    self.inflight_async.insert(pending.action.id.clone(), pending);
                }
            }
            let mut retained = VecDeque::new();
            while let Some(pending) = self.async_actions.pop_front() {
                if parallel_frame(&pending.action) {
                    actions.push(pending.action.clone());
                    self.inflight_async.insert(pending.action.id.clone(), pending);
                } else { retained.push_back(pending); }
            }
            self.async_actions = retained;
            return if actions.is_empty() { ConcurrentState::Actions(vec![action]) } else { ConcurrentState::Actions(actions) };
        }
        match state {
            State::Waiting => ConcurrentState::Waiting,
            State::Returned(value) => ConcurrentState::Returned(value),
            State::Failed(error) => ConcurrentState::Failed(error),
            State::Action(_) => ConcurrentState::Waiting,
        }
    }
    pub fn inflight_actions(&self) -> Vec<Action> {
        self.inflight_async.values().map(|pending| pending.action.clone()).collect()
    }
    fn refresh_instruction_segment(&mut self) {
        self.fuel = self.segment_limit;
        self.line_instructions.clear();
        // Preserve `loop_guard` across host tool suspensions so a loop calling
        // a host tool repeatedly with identical state cannot bypass detection.
    }


    /// Lightweight deterministic state fingerprint of the active frame + enclosing
    /// lexical environments + host queues, used by the React/Vue-style infinite loop
    /// guard to detect loops executing thousands of iterations with zero state change.
    fn loop_state_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();

        fn hash_val(val: &VmValue, heap: &super::heap::Heap, depth: u8, h: &mut std::collections::hash_map::DefaultHasher) {
            std::mem::discriminant(val).hash(h);
            match val {
                VmValue::Undefined | VmValue::Null => {}
                VmValue::Boolean(b) => b.hash(h),
                VmValue::Symbol(id) => id.hash(h),
                VmValue::Number(n) => n.get().to_bits().hash(h),
                VmValue::String(s) => {
                    s.len().hash(h);
                    let bytes = s.as_bytes();
                    if bytes.len() <= 64 {
                        bytes.hash(h);
                    } else {
                        bytes[..32].hash(h);
                        bytes[bytes.len() - 32..].hash(h);
                    }
                }
                VmValue::Utf16(u) => {
                    u.len().hash(h);
                    if let Some(first) = u.first() { first.hash(h); }
                    if let Some(last) = u.last() { last.hash(h); }
                }
                VmValue::Promise(pid) => format!("{pid:?}").hash(h),
                VmValue::Reference(id) => {
                    if let Ok(node) = heap.get(*id) {
                        std::mem::discriminant(node).hash(h);
                        match node {
                            HeapNode::Array(items) => {
                                items.len().hash(h);
                                if depth > 0 {
                                    if let Some(first) = items.first() {
                                        hash_val(first, heap, depth - 1, h);
                                    }
                                    if let Some(last) = items.last() {
                                        hash_val(last, heap, depth - 1, h);
                                    }
                                }
                            }
                            HeapNode::Object(props) => {
                                props.len().hash(h);
                                if depth > 0 {
                                    for (k, v) in props.iter().take(16) {
                                        k.hash(h);
                                        hash_val(v, heap, depth - 1, h);
                                    }
                                }
                            }
                            HeapNode::Iterator(it) => {
                                it.cursor.hash(h);
                                it.limit.hash(h);
                            }
                            HeapNode::Collection(col) => {
                                format!("{col:?}").len().hash(h);
                            }
                            _ => id.hash(h),
                        }
                    } else {
                        id.hash(h);
                    }
                }
            }
        }

        self.frames.len().hash(&mut h);
        for f in &self.frames {
            f.function.hash(&mut h);
            f.pc.hash(&mut h);
        }
        self.log_bytes.hash(&mut h);
        self.async_actions.len().hash(&mut h);
        self.inflight_async.len().hash(&mut h);
        if let Some(frame) = self.frames.last() {
            if let Some(locals) = &frame.vm_locals {
                locals.len().hash(&mut h);
                for (k, v) in locals {
                    k.hash(&mut h);
                    hash_val(v, &self.heap, 1, &mut h);
                }
            }
            let mut env_opt = frame.env;
            let mut hops = 0u8;
            while let Some(env_id) = env_opt {
                if hops >= 4 {
                    break;
                }
                hops += 1;
                if let Ok(HeapNode::Environment { parent, bindings, .. }) = self.heap.get(env_id) {
                    bindings.len().hash(&mut h);
                    for (k, v) in bindings {
                        if k.starts_with('\0') {
                            continue;
                        }
                        k.hash(&mut h);
                        hash_val(v, &self.heap, 1, &mut h);
                    }
                    env_opt = *parent;
                } else {
                    break;
                }
            }
        }
        h.finish()
    }

    fn infinite_loop_error(&self, reason: &str, detail: String) -> Value {
        let hot = self.hot_lines_snapshot(8);
        let work_loc = self.work_site().map(|(_, at)| at);
        let snippet = work_loc
            .as_ref()
            .and_then(|at| crate::format_source_snippet(&self.program.source, at.line, at.column));
        json!({
            "name": "InfiniteLoopError",
            "code": "INFINITE_LOOP_DETECTED",
            "reason": reason,
            "message": detail,
            "total_instructions": self.total_instructions,
            "location": work_loc,
            "stack": self.stack(),
            "snippet": snippet,
            "hot_lines": hot
        })
    }
    /// Must run between instructions: temporaries live only in frames and roots.
    fn collect_garbage(&mut self) -> Result<()> {
        self.async_promises.retain(|id| match self.heap.get(*id) {
            Ok(HeapNode::Promise { outcome: None, .. }) => true,
            Ok(HeapNode::Promise { outcome: Some(super::promise::Outcome::Rejected(_)), handled: false, .. }) => true,
            _ => false,
        });
        let mut roots = self.promises.roots();
        self.callback_roots(&mut roots);
        roots.extend(self.async_promises.iter().copied().map(VmValue::Reference));
        roots.extend(self.heap.generators.iter().filter(|(_, g)| g.pending()).map(|(id, _)| VmValue::Reference(*id)));
        roots.extend(self.root_result.iter().cloned());
        roots.extend(self.last_root_vm_value.iter().cloned());
        roots.extend(
            self.active_segment_rollback
                .values()
                .flatten()
                .map(|(v, _)| v.clone()),
        );
        roots.extend(
            self.builtin_namespaces
                .values()
                .copied()
                .map(VmValue::Reference),
        );
        roots.extend(self.async_actions.iter().map(|action| VmValue::Reference(action.promise)));
        roots.extend(self.active_async_action.iter().map(|action| VmValue::Reference(action.promise)));
        roots.extend(self.active_reaction.iter().map(|action| VmValue::Reference(action.promise)));
        roots.extend(self.active_async_batch.iter().map(|action| VmValue::Reference(action.promise)));
        roots.extend(self.inflight_async.values().map(|action| VmValue::Reference(action.promise)));
        roots.extend(self.forwarding.values().chain(self.adopting.values()).flatten().copied().map(VmValue::Reference));
        for reaction in self.reactions.values() {
            roots.extend([reaction.fulfilled.clone(), reaction.rejected.clone(), VmValue::Reference(reaction.target)]);
            roots.extend(reaction.origin.iter().copied().map(VmValue::Reference));
        }
        for frame in self.frames.iter().chain(self.continuations.values().flat_map(|c| c.frames.iter())) {
            roots.extend(frame.constructed.iter().cloned());
            roots.extend(frame.derived_env.map(VmValue::Reference));
            roots.extend(frame.super_env.map(VmValue::Reference));
            roots.extend(frame.generator.map(VmValue::Reference));
            roots.extend(frame.generator_function.iter().cloned());
            if let Some(locals) = &frame.vm_locals { roots.extend(locals.values().cloned()); }
            roots.extend(frame.origin.iter().copied().map(VmValue::Reference));
            roots.extend(frame.executor.map(VmValue::Reference));
            roots.extend(
                frame
                    .env
                    .iter()
                    .chain(frame.handler_envs.iter().flatten())
                    .map(|id| VmValue::Reference(*id)),
            );
        }
        roots.extend(self.module_env.map(VmValue::Reference));
        roots.extend(self.required.values().copied().map(VmValue::Reference));
        self.heap.collect(&roots)?;
        let heap = &self.heap;
        self.throw_sites.retain(|id, _| heap.get(*id).is_ok());
        Ok(())
    }
    fn work_site(&self) -> Option<(String, Location)> {
        self.frames.iter().rev().find_map(|frame| {
            if frame.function.starts_with("$$") { frame.work_origin.clone() }
            else {
                self.program.functions.get(&frame.function)?.code
                    .get(frame.pc.saturating_sub(1)).map(|i|(frame.function.clone(), i.at.clone()))
            }
        })
    }
    fn push_frame(&mut self, mut frame: Frame) {
        if frame.function.starts_with("$$") && frame.work_origin.is_none() {
            frame.work_origin = self.work_site();
        }
        self.frames.push(frame);
    }
    fn budget_error(&self) -> Value {
        let hot = self.hot_lines_snapshot(8);
        let work_loc = self.work_site().map(|(_, at)| at);
        let snippet = work_loc
            .as_ref()
            .and_then(|at| crate::format_source_snippet(&self.program.source, at.line, at.column));
        json!({
            "name": "ResourceLimitError",
            "code": "INSTRUCTION_BUDGET_EXCEEDED",
            "message": format!(
                "Instruction budget exceeded: used {} of {} instructions (total {}). Check hot_lines for runaway loops.",
                self.segment_limit.saturating_sub(self.fuel),
                self.segment_limit,
                self.total_instructions
            ),
            "limit": self.segment_limit,
            "used": self.segment_limit.saturating_sub(self.fuel),
            "total_instructions": self.total_instructions,
            "total_vm_steps": self.total_vm_steps,
            "location": work_loc,
            "stack": self.stack(),
            "snippet": snippet,
            "hot_lines": hot
        })
    }
    /// Import host state into the serialized VM heap, shared by REPL segments.
    pub fn set_global_json(&mut self, name: &str, value: Value) -> Result<()> {
        self.heap.initialize_intrinsics()?;
        let Some(VmValue::Reference(global)) = self.heap.intrinsic("globalThis") else {
            anyhow::bail!("VM global object unavailable");
        };
        let value = self.heap.from_json(&value)?;
        self.heap.set_property(global, name.into(), value)
    }

    pub fn remember_failed_edit(&mut self, draft: Value) -> Result<()> {
        self.set_global_json("__lastFailedEdit", draft)?;
        let Some(VmValue::Reference(global)) = self.heap.intrinsic("globalThis") else {
            anyhow::bail!("VM global object unavailable");
        };
        let newest = self.heap.property(global, "__lastFailedEdit")?;
        let prior = match self.heap.property(global, "__failedEdits")? {
            VmValue::Reference(id) => match self.heap.get(id)? {
                HeapNode::Array(items) => &items[items.len().saturating_sub(2)..],
                _ => &[],
            },
            _ => &[],
        };
        let ring = self.heap.allocate(HeapNode::Array(prior.iter().cloned().chain([newest]).collect()))?;
        self.heap.set_property(global, "__failedEdits".into(), VmValue::Reference(ring))
    }

    /// Mount named raw text buffers (from `run_js({ code, buffers })`) into the
    /// turn-scoped in-memory buffer store and return `(id, line_count, byte_len)` receipts.
    pub fn mount_buffers(&mut self, buffers: BTreeMap<String, String>) -> Vec<(String, usize, usize)> {
        let mut mounted = Vec::with_capacity(buffers.len());
        for (id, content) in buffers {
            let lines = if content.is_empty() { 0 } else { content.lines().count() };
            let bytes = content.len();
            self.named_buffers.insert(id.clone(), content);
            mounted.push((id, lines, bytes));
        }
        mounted
    }

    /// Synchronous native implementation of the built-in `buf.*` RAM-disk namespace.
    pub(super) fn call_buf_builtin(&mut self, method: &str, args: &[VmValue]) -> Result<VmValue> {
        let str_arg = |idx: usize, label: &str| -> Result<String> {
            match args.get(idx) {
                Some(VmValue::String(s)) => Ok(s.clone()),
                _ => bail!("TypeError: buf.{method}() requires a string `{label}` argument"),
            }
        };
        let available_list = || -> String {
            if self.named_buffers.is_empty() {
                "none".to_owned()
            } else {
                self.named_buffers.keys().cloned().collect::<Vec<_>>().join(", ")
            }
        };
        match method {
            "read" => {
                let id = str_arg(0, "id")?;
                let Some(content) = self.named_buffers.get(&id) else {
                    bail!(
                        "UNKNOWN_BUFFER: buffer {:?} not found (available: [{}])",
                        id,
                        available_list()
                    );
                };
                Ok(VmValue::String(content.clone()))
            }
            "has" => {
                let id = str_arg(0, "id")?;
                Ok(VmValue::Boolean(self.named_buffers.contains_key(&id)))
            }
            "list" => {
                let keys = self
                    .named_buffers
                    .keys()
                    .map(|k| Value::String(k.clone()))
                    .collect::<Vec<_>>();
                self.heap.from_json(&Value::Array(keys))
            }
            "info" => {
                let id = str_arg(0, "id")?;
                let Some(content) = self.named_buffers.get(&id) else {
                    bail!(
                        "UNKNOWN_BUFFER: buffer {:?} not found (available: [{}])",
                        id,
                        available_list()
                    );
                };
                let lines = if content.is_empty() { 0 } else { content.lines().count() };
                self.heap.from_json(&json!({
                    "id": id,
                    "lines": lines,
                    "bytes": content.len(),
                }))
            }
            "slice" => {
                let id = str_arg(0, "id")?;
                let Some(content) = self.named_buffers.get(&id) else {
                    bail!(
                        "UNKNOWN_BUFFER: buffer {:?} not found (available: [{}])",
                        id,
                        available_list()
                    );
                };
                let start = match args.get(1) {
                    Some(VmValue::Number(n)) if n.get() >= 1.0 => n.get() as usize,
                    None | Some(VmValue::Undefined) => 1,
                    _ => bail!("TypeError: buf.slice() start_line must be a positive integer"),
                };
                let all_lines: Vec<&str> = content.lines().collect();
                let end = match args.get(2) {
                    Some(VmValue::Number(n)) if n.get() >= 1.0 => (n.get() as usize).min(all_lines.len()),
                    None | Some(VmValue::Undefined) => all_lines.len(),
                    _ => bail!("TypeError: buf.slice() end_line must be a positive integer"),
                };
                if start > all_lines.len() || end < start {
                    return Ok(VmValue::String(String::new()));
                }
                Ok(VmValue::String(all_lines[start - 1..end].join("\n")))
            }
            "set" => {
                let id = str_arg(0, "id")?;
                ensure!(!id.trim().is_empty(), "buf.set() requires a non-empty buffer id");
                let content = str_arg(1, "content")?;
                self.named_buffers.insert(id, content);
                Ok(VmValue::Undefined)
            }
            "delete" => {
                let id = str_arg(0, "id")?;
                Ok(VmValue::Boolean(self.named_buffers.remove(&id).is_some()))
            }
            other => bail!("TypeError: buf.{other} is not a function"),
        }
    }

    pub fn resume_action(&mut self, id: &str, value: Value, failed: bool) -> Result<()> {
        if failed && stops_program(&value) {
            let at = self.inflight_async.get(id).map(|p| p.action.at.clone())
                .or_else(|| self.pending.as_ref().filter(|p| p.id == id).map(|p| p.at.clone()))
                .context("unknown or already completed action")?;
            self.inflight_async.remove(id);
            let mut error = value;
            error["location"] = json!(at);
            self.fail_capacity(error);
            return Ok(());
        }
        if let Some(pending) = self.inflight_async.get(id).cloned() {
            let outcome = if failed { super::promise::Outcome::Rejected(self.host_error(value, &pending.action.at)) }
                else { super::promise::Outcome::Fulfilled(self.heap.from_json(&value)?) };
            self.promises.settle_heap_promise(&mut self.heap, pending.promise, outcome)?;
            self.inflight_async.remove(id);
            return Ok(());
        }
        ensure!(self.pending.as_ref().is_some_and(|action| action.id == id), "unknown or already completed action");
        self.resume(value, failed)
    }
    pub fn resume(&mut self, value: Value, failed: bool) -> Result<()> {
        ensure!(
            self.program.version == VERSION,
            "program language version changed; original source and results remain saved"
        );
        ensure!(self.program.prelude_hash == super::prelude::hash(), "program prelude changed");
        self.migrate_frames()?;
        if failed && stops_program(&value) {
            let mut error = value;
            error["location"] = json!(self.pending.as_ref().context("no suspended effect")?.at);
            self.fail_capacity(error);
            return Ok(());
        }
        ensure!(self.pending.is_some(),"no suspended effect");
        if !self.active_async_batch.is_empty() {
            let action = self.pending.as_ref().context("no suspended batch")?.clone();
            let results = if failed {
                vec![(true, value); self.active_async_batch.len()]
            } else {
                let items = value.as_array().context("async read batch must return per-item results")?;
                ensure!(items.len() == self.active_async_batch.len(), "async read batch result count mismatch");
                items.iter().map(|item| {
                    let failed = item.get("failed").and_then(Value::as_bool).context("async read item missing failed flag")?;
                    let value = item.get("value").cloned().context("async read item missing value")?;
                    Ok((failed, value))
                }).collect::<Result<Vec<_>>>()?
            };
            let mut outcomes = Vec::with_capacity(results.len());
            for (failed, value) in results {
                outcomes.push(if failed { super::promise::Outcome::Rejected(self.host_error(value, &action.at)) }
                    else { super::promise::Outcome::Fulfilled(self.heap.from_json(&value)?) });
            }
            self.pending = None;
            for (item, outcome) in std::mem::take(&mut self.active_async_batch).into_iter().zip(outcomes) {
                self.promises.settle_heap_promise(&mut self.heap, item.promise, outcome)?;
            }
            return Ok(());
        }
        // A required library becomes an object of its methods, kept for this run.
        let linked = match self.pending.as_ref().map(|action| &action.kind) {
            Some(ActionKind::Require { library }) if !failed => Some(self.link(&library.clone(), &value)?),
            _ => None,
        };
        let imported = if !failed && ((self.active_async_action.is_some() || self.active_reaction.is_some()) || self.pending.as_ref().and_then(|action| action.destination.as_ref()).is_some()) {
            Some(match linked { Some(module) => module, None => self.heap.from_json(&value)? })
        } else { None };
        let action = self.pending.take().context("no suspended effect")?;
        if let Some(pending) = self.active_async_action.take().or_else(|| self.active_reaction.take()) {
            ensure!(pending.action.id == action.id, "async effect id mismatch");
            let outcome = if failed {
                super::promise::Outcome::Rejected(self.host_error(value, &action.at))
            } else {
                super::promise::Outcome::Fulfilled(imported.context("missing imported async result")?)
            };
            self.promises.settle_heap_promise(&mut self.heap, pending.promise, outcome)?;
            return Ok(());
        }
        if failed {
            self.raise(value, &action.at);
        } else if let Some(name) = action.destination {
            let value = imported.context("missing imported effect result")?;
            self.frames.last_mut().context("effect has no caller frame")?
                .vm_locals.as_mut().context("missing VM locals")?.insert(name, value);
        }
        Ok(())
    }
    pub fn set_skip_gc_on_suspend(&mut self, skip: bool) {
        self.skip_gc_on_suspend = skip;
    }

    pub fn next(&mut self) -> State {
        let state = self.run_until_suspended();
        if matches!(state, State::Returned(_) | State::Failed(_)) {
            if matches!(state, State::Failed(_)) {
                if let Some(environment) = self.module_env {
                    for (name, previous) in std::mem::take(&mut self.active_segment_rollback) {
                        let _ = self.heap.rollback_segment_binding(environment, &name, previous);
                    }
                } else {
                    self.active_segment_rollback.clear();
                }
            } else {
                self.active_segment_rollback.clear();
            }
        }
        // The host snapshots a suspended program, so leave no garbage in it.
        // Synchronous in-memory runners (CadVm) disable this to avoid O(calls) full-heap GC.
        if !self.skip_gc_on_suspend
            && matches!(state, State::Action(_) | State::Waiting)
            && self.heap.has_uncollected()
        {
            if let Err(error) = self.collect_garbage() {
                return self.collection_failed(error);
            }
        }
        state
    }

}
