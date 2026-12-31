impl Runtime {
    fn migrate_frames(&mut self) -> Result<()> {
        for frame in &mut self.frames {
            if frame.vm_locals.is_none() {
                let mut values = BTreeMap::new();
                for (name, value) in &frame.locals {
                    values.insert(name.clone(), self.heap.from_json(value)?);
                }
                frame.vm_locals = Some(values);
                frame.locals.clear();
            }
        }
        Ok(())
    }

    /// The variables an AI function sees: every frame of the call chain, each
    /// through its own scope chain, inner bindings shadowing outer ones.
    /// Temporaries and names still in their dead zone are not included.
    pub fn named_bindings(&self) -> BTreeMap<String, Value> {
        if let Some(action) = self.active_async_action.as_ref().or(self.active_reaction.as_ref()) { return action.scope.clone(); }
        let export = |value: &VmValue| {
            self.heap.to_json(value).unwrap_or_else(|error| {
                json!({"$vm_unavailable":format!("value cannot be represented as JSON: {error:#}")})
            })
        };
        let mut bindings = BTreeMap::new();
        for frame in &self.frames {
            if frame.function.starts_with("$$") { continue; }
            for env in frame.origin.iter().copied().chain(frame.env) {
                let mut chain = Vec::new();
                let mut current = Some(env);
                while let Some(id) = current {
                    if chain.contains(&id) {
                        break;
                    }
                    chain.push(id);
                    current = self.heap.environment_parent(id).ok().flatten();
                }
                for id in chain.iter().rev() {
                    for (name, value) in self.heap.initialized_bindings(*id).unwrap_or_default() {
                        if name.starts_with("$$") || name.starts_with('\0') { continue; }
                        if self.builtin_namespaces.get(&name).is_some_and(|b| value == VmValue::Reference(*b)) {
                            continue;
                        }
                        // Undefined and functions are not data, but they still
                        // shadow any outer variable of the same name.
                        if self.heap.json_absent(&value) {
                            bindings.remove(&name);
                        } else {
                            bindings.insert(name, export(&value));
                        }
                    }
                }
            }
            if frame.env.is_none() {
                if let Some(locals) = &frame.vm_locals {
                    bindings.extend(
                        locals
                            .iter()
                            .filter(|(name, _)| !is_temp(name))
                            .map(|(name, value)| (name.clone(), export(value))),
                    );
                } else {
                    bindings.extend(frame.locals.iter().filter(|(name, _)| !is_temp(name))
                        .map(|(name, value)| (name.clone(), value.clone())));
                }
            } else {
                bindings.extend(frame.locals.iter().filter(|(name, _)| !is_temp(name))
                    .map(|(name, value)| (name.clone(), value.clone())));
            }
        }
        // A completed REPL segment has no active frame, but its module scope
        // remains the durable source of bindings for the next segment.
        if self.frames.is_empty() {
            if let Some(environment) = self.module_env {
                for (name, value) in self.heap.initialized_bindings(environment).unwrap_or_default() {
                    if name.starts_with("$$") || name.starts_with('\0') { continue; }
                    if self.builtin_namespaces.get(&name).is_some_and(|b| value == VmValue::Reference(*b)) {
                        continue;
                    }
                    if self.heap.json_absent(&value) {
                        bindings.remove(&name);
                    } else {
                        bindings.insert(name, export(&value));
                    }
                }
            }
        }
        bindings
    }

    fn capture_env_chain(&self, start: HeapId) -> Vec<HeapId> {
        let mut chain = Vec::new();
        let mut current = Some(start);
        while let Some(id) = current {
            if chain.contains(&id) {
                break;
            }
            chain.push(id);
            current = self.heap.environment_parent(id).ok().flatten();
        }
        chain
    }

    fn record_scope_binding(
        &self,
        scope: &mut BTreeMap<String, Value>,
        bare_required_ids: &BTreeSet<HeapId>,
        name: &str,
        value: &VmValue,
    ) {
        const MAX_SCOPE_VALUE_BYTES: usize = 128 * 1024;
        if name.starts_with("$$") || name.starts_with('\0') || is_temp(name) {
            return;
        }
        if self.heap.json_absent(value)
            || matches!(value, VmValue::Reference(id) if bare_required_ids.contains(id) || self.builtin_namespaces.values().any(|b| b == id))
        {
            scope.remove(name);
            return;
        }
        let Ok(exported) = self.heap.to_json(value) else {
            return;
        };
        let is_context = exported.get("messages").is_some_and(Value::is_array);
        let is_resource_handle = exported.get("__ref").is_some()
            || (exported.get("path").and_then(Value::as_str).is_some()
                && exported.get("content").and_then(Value::as_str).is_some())
            || (exported.get("exit_code").is_some()
                && (exported.get("stdout").is_some() || exported.get("stderr").is_some()));
        let max_bytes = if is_resource_handle {
            4 * 1024 * 1024
        } else {
            MAX_SCOPE_VALUE_BYTES
        };
        if !is_context {
            let serialized = exported.to_string();
            if serialized.len() > max_bytes {
                let preview: String = serialized.chars().take(512).collect();
                scope.insert(
                    name.to_owned(),
                    json!({
                        "$summarized": true,
                        "bytes": serialized.len(),
                        "preview": preview,
                    }),
                );
                return;
            }
        }
        scope.insert(name.to_owned(), exported);
    }

    fn collect_libraries_in_value(
        &self,
        value: &VmValue,
        required_by_id: &BTreeMap<HeapId, String>,
        seen: &mut BTreeSet<HeapId>,
        found: &mut BTreeSet<String>,
        depth: usize,
    ) {
        let VmValue::Reference(id) = *value else { return };
        if let Some(lib) = required_by_id.get(&id) {
            if lib != "host" {
                found.insert(lib.clone());
            }
            return;
        }
        if depth >= 16 || !seen.insert(id) {
            return;
        }
        match self.heap.get(id) {
            Ok(HeapNode::Object(props)) => {
                for (_, prop) in props {
                    self.collect_libraries_in_value(prop, required_by_id, seen, found, depth + 1);
                }
            }
            Ok(HeapNode::Array(items)) => {
                for item in items {
                    self.collect_libraries_in_value(item, required_by_id, seen, found, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn capture_virtual_metadata(
        &self,
        env: Option<HeapId>,
        values: &[VmValue],
        include_active_frame: bool,
    ) -> Option<Box<ActionScope>> {
        let required_by_id: BTreeMap<HeapId, String> = self
            .required
            .iter()
            .map(|(name, id)| {
                (
                    *id,
                    name.strip_suffix("/promises").unwrap_or(name).to_owned(),
                )
            })
            .collect();
        let bare_required_ids: BTreeSet<HeapId> = self.required.values().copied().collect();
        let mut scope = BTreeMap::new();
        let mut libraries = BTreeSet::new();
        let mut seen = BTreeSet::new();

        for value in values {
            self.collect_libraries_in_value(value, &required_by_id, &mut seen, &mut libraries, 0);
        }

        let mut env_ids = Vec::new();
        if let Some(id) = env {
            for item in self.capture_env_chain(id).into_iter().rev() {
                if !env_ids.contains(&item) {
                    env_ids.push(item);
                }
            }
        }
        if include_active_frame {
            if let Some(frame) = self.frames.last() {
                for start in frame.origin.iter().copied().chain(frame.env) {
                    for item in self.capture_env_chain(start).into_iter().rev() {
                        if !env_ids.contains(&item) {
                            env_ids.push(item);
                        }
                    }
                }
            }
        }

        for id in env_ids {
            let is_module_root = Some(id) == self.module_env;
            for (name, value) in self.heap.initialized_bindings(id).unwrap_or_default() {
                self.record_scope_binding(&mut scope, &bare_required_ids, &name, &value);
                if name.starts_with("$$") || name.starts_with('\0') || is_temp(&name) {
                    continue;
                }
                let is_bare_module_require = is_module_root
                    && matches!(value, VmValue::Reference(ref_id) if bare_required_ids.contains(&ref_id));
                if !is_bare_module_require {
                    self.collect_libraries_in_value(
                        &value,
                        &required_by_id,
                        &mut seen,
                        &mut libraries,
                        0,
                    );
                }
            }
        }

        if include_active_frame {
            if let Some(frame) = self.frames.last() {
                let mut used_vm_locals = false;
                if frame.env.is_none() {
                    if let Some(locals) = &frame.vm_locals {
                        used_vm_locals = true;
                        for (name, value) in locals {
                            self.record_scope_binding(&mut scope, &bare_required_ids, name, value);
                            if !is_temp(name) {
                                self.collect_libraries_in_value(
                                    value,
                                    &required_by_id,
                                    &mut seen,
                                    &mut libraries,
                                    0,
                                );
                            }
                        }
                    }
                }
                if !used_vm_locals {
                    for (name, value) in &frame.locals {
                        if !is_temp(name) {
                            scope.insert(name.clone(), value.clone());
                        }
                    }
                }
            }
        }

        let libraries: Vec<String> = libraries.into_iter().collect();
        if scope.is_empty() && libraries.is_empty() {
            None
        } else {
            Some(Box::new(ActionScope { variables: scope, libraries }))
        }
    }
    /// Conservative reachability over the remaining control flow. Include
    /// back-edges and exception handlers; never infer liveness from comments.
    fn collect_dead_bindings(&mut self) {
        fn expression(value: &Expr, names: &mut std::collections::BTreeSet<String>) {
            match value {
                Expr::Variable(name) => {
                    names.insert(name.clone());
                }
                Expr::Array(items) | Expr::Template(items) | Expr::NodeBuiltin(_, items) | Expr::RegExp(items) => {
                    for item in items {
                        expression(item, names);
                    }
                }
                Expr::Object(fields) => {
                    for (_, item) in fields {
                        expression(item, names);
                    }
                }
                Expr::Member(a, b) | Expr::Binary(_, a, b) => {
                    expression(a, names);
                    expression(b, names);
                }
                Expr::Unary(_, a) | Expr::Stringify(a) | Expr::ParseJson(a) => expression(a, names),
                Expr::Conditional(a, b, c) => {
                    expression(a, names);
                    expression(b, names);
                    expression(c, names);
                }
                Expr::StringMethod(a, _, args) => {
                    expression(a, names);
                    for arg in args {
                        expression(arg, names);
                    }
                }
                Expr::Value(_) | Expr::Utf16(_) | Expr::Undefined | Expr::Function(_) | Expr::Native(_) | Expr::Intrinsic(_) => {}
            }
        }
        for frame in &mut self.frames {
            let code = &self.program.functions[&frame.function].code;
            let mut pending = vec![frame.pc];
            pending.extend(frame.handlers.iter().map(|(target, _)| *target));
            let mut visited = std::collections::BTreeSet::new();
            let mut live = std::collections::BTreeSet::new();
            let mut dynamic_scope = false;
            while let Some(pc) = pending.pop() {
                if pc >= code.len() || !visited.insert(pc) {
                    continue;
                }
                let mut next = true;
                match &code[pc].op {
                    Op::Set(_, e) | Op::Declare(_, e) => expression(e, &mut live),
                    Op::EnterScope(_) | Op::EnterFunctionBody | Op::LeaveScope | Op::CopyScope | Op::GeneratorStart => {}
                    Op::Yield { value, return_target, delegated, .. } => {
                        expression(value, &mut live);
                        if !delegated { pending.push(*return_target); }
                    }
                    Op::SetMember { object, key, value } => { expression(object, &mut live); expression(key, &mut live); expression(value, &mut live); }
                    Op::Await { value, .. } => expression(value, &mut live),
                    Op::Return(e) | Op::Throw(e) => {
                        expression(e, &mut live);
                        next = false;
                    }
                    Op::Branch(e, target) => {
                        expression(e, &mut live);
                        pending.push(*target);
                    }
                    Op::Jump(target) => {
                        pending.push(*target);
                        next = false;
                    }
                    Op::ForNext {
                        items, index, end, ..
                    } => {
                        live.insert(items.clone());
                        live.insert(index.clone());
                        pending.push(*end);
                    }
                    Op::Catch { target, .. } => pending.push(*target),
                    Op::EndCatch => {}
                    Op::Append { target, items, .. } => {
                        live.insert(target.clone());
                        for item in items {
                            expression(item, &mut live);
                        }
                    }
                    Op::Effect(_, effect) => match effect {
                        Effect::PromiseCreate { value, .. } => expression(value, &mut live),
                        Effect::PromiseConstruct { executor } => expression(executor, &mut live),
                        Effect::Require(_) => {}
                        Effect::RequireValue(value) => expression(value, &mut live),
                        Effect::Tool(name, args) => {
                            dynamic_scope |= name == "read_scope";
                            for arg in args {
                                expression(arg, &mut live);
                            }
                        }
                        Effect::Call(_, args) => {
                            for arg in args {
                                expression(arg, &mut live);
                            }
                        }
                        Effect::Apply { callee, args } => { expression(callee, &mut live); expression(args, &mut live); },
                        Effect::Invoke(call) | Effect::Construct(call)=>{expression(&call.callee,&mut live);expression(&call.receiver,&mut live);expression(&call.args,&mut live);if let Some(label)=&call.label{expression(label,&mut live);}},
                        Effect::MethodApply { receiver, args, .. } => { expression(receiver, &mut live); expression(args, &mut live); },
                        Effect::DynamicMethodApply { receiver, name, args } => { expression(receiver, &mut live); expression(name, &mut live); expression(args, &mut live); },
                        Effect::Dynamic { callee: target, args }
                        | Effect::Method { receiver: target, args, .. } => {
                            expression(target, &mut live);
                            for arg in args {
                                expression(arg, &mut live);
                            }
                        }
                    },
                }
                if next {
                    pending.push(pc + 1);
                }
            }
            if let Some(Action {
                kind: ActionKind::Tool { name, args },
                ..
            }) = &self.pending
            {
                if name == "read_scope" {
                    if let Some(target_name) = args.first().and_then(|v| v["name"].as_str()) {
                        live.insert(target_name.to_owned());
                    }
                }
            }
            // Source-level variables are visible to future AI scopes even
            // when deterministic code no longer references them. Only
            // compiler-generated temporaries may be garbage-collected here.
            frame.locals.retain(|name, _| {
                !name.starts_with("$temp") || live.contains(name) || dynamic_scope
            });
            if let Some(locals) = &mut frame.vm_locals {
                locals.retain(|name, _| !name.starts_with("$temp") || live.contains(name) || dynamic_scope);
            }
        }
    }
    /// Node's per-module `module` / `exports` pair (`module.exports === exports`),
    /// as an environment directly above `parent`. Installed for every program
    /// the compiler marked `commonjs`, whichever way the runtime is built, so a
    /// user program sees the same bindings under `Runtime::new` and when it is
    /// mounted on a bootstrap snapshot.
    fn commonjs_environment(
        heap: &mut super::heap::Heap,
        parent: Option<HeapId>,
    ) -> Result<HeapId> {
        let exports = heap.allocate(HeapNode::Object(Vec::new()))?;
        let module = heap.allocate(HeapNode::Object(vec![(
            "exports".into(),
            VmValue::Reference(exports),
        )]))?;
        let bindings = [
            ("module".to_owned(), VmValue::Reference(module)),
            ("exports".to_owned(), VmValue::Reference(exports)),
        ];
        heap.new_environment(parent, bindings.into(), BTreeSet::new())
    }
    pub fn new(program: Program, entry: &str, args: Vec<Value>) -> Result<Self> {
        Self::new_with_scope(program, entry, args, BTreeMap::new())
    }
    /// Inherited caller names become the outermost scope. The top-level flow
    /// runs in the module environment itself; any other entry gets an empty
    /// module environment above its own.
    fn new_with_scope(
        program: Program,
        entry: &str,
        args: Vec<Value>,
        inherited_scope: BTreeMap<String, Value>,
    ) -> Result<Self> {
        ensure!(program.version == VERSION, "unsupported program version");
        ensure!(program.prelude_hash == super::prelude::hash(), "program prelude changed");
        let mut heap = super::heap::Heap::default();
        super::js_functions::install(&mut heap)?;
        for (id,function) in &program.functions {heap.register_function_length(id,function.length);heap.register_constructor(id,function.constructable);heap.register_generator(id,function.is_generator,function.is_async);}
        heap.initialize_intrinsics()?;
        let inherited = if inherited_scope.is_empty() {
            None
        } else {
            let mut bindings = BTreeMap::new();
            for (name, value) in &inherited_scope {
                bindings.insert(name.clone(), heap.from_json(value)?);
            }
            Some(heap.new_environment(None, bindings, BTreeSet::new())?)
        };
        let inherited = if program.commonjs {
            Some(Self::commonjs_environment(&mut heap, inherited)?)
        } else {
            inherited
        };
        let args = args
            .iter()
            .map(|value| heap.from_json(value))
            .collect::<Result<Vec<_>>>()?;
        let module_entry = program.functions.get(entry).is_some_and(|f| f.module);
        // An implementation with top-level statements runs them first, in the
        // module scope its functions close over, then continues into the entry.
        let mut init_frame = None;
        let (frame, module_env) = if entry != super::ENTRY && program.functions.contains_key(super::MODULE_INIT) {
            let init = Self::vm_frame(&program, &mut heap, inherited, super::MODULE_INIT, Vec::new(), None)?;
            let env = init.env.context("module initialization has no scope")?;
            init_frame = Some(init);
            (Self::vm_frame(&program, &mut heap, Some(env), entry, args, None)?, env)
        } else if module_entry {
            let frame = Self::vm_frame(&program, &mut heap, inherited, entry, args, None)?;
            let env = frame.env.context("entry frame has no scope")?;
            (frame, env)
        } else {
            let module_env = heap.new_environment(inherited, BTreeMap::new(), BTreeSet::new())?;
            let frame = Self::vm_frame(&program, &mut heap, Some(module_env), entry, args, None)?;
            (frame, module_env)
        };
        // Top-level function declarations are hoisted into the module scope.
        // Nested functions have ids containing '/' and are bound where declared.
        for (id, function) in &program.functions {
            if !function.module && !id.contains('/') {
                let closure = heap.allocate(HeapNode::Closure {
                    function: id.clone(),
                    environment: module_env,
                })?;
                heap.define_binding(module_env, id, VmValue::Reference(closure))?;
            }
        }
        Ok(Self {
            program,
            scoped_calls: true,
            frames: std::iter::once(frame).chain(init_frame).collect(),
            inherited_scope,
            named_buffers: BTreeMap::new(),
            promises: Default::default(),
            continuations: BTreeMap::new(),
            next_continuation: 0,
            microtasks: BTreeMap::new(),
            forwarding: BTreeMap::new(),
            adopting: BTreeMap::new(),
            reactions: BTreeMap::new(),
            async_promises: Vec::new(),
            root_result: None,
            throw_sites: BTreeMap::new(),
            heap,
            module_env: Some(module_env),
            pending: None,
            async_actions: VecDeque::new(),
            active_async_action: None,
            active_reaction: None,
            active_async_batch: Vec::new(),
            inflight_async: BTreeMap::new(),
            logs: Vec::new(),
            log_bytes: 0,
            rejected_console: None,
            required: BTreeMap::new(),
            finished: false,
            result: Value::Null,
            error: None,
            fuel: INSTRUCTION_LIMIT,
            segment_limit: INSTRUCTION_LIMIT,
            total_instructions: 0,
            total_vm_steps: 0,
            line_instructions: BTreeMap::new(),
            active_segment_rollback: BTreeMap::new(),
            builtin_namespaces: BTreeMap::new(),
            unbounded_instructions: false,
            loop_guard: BTreeMap::new(),
            next_segment: 0,
            retain_root_vm_value: false,
            last_root_vm_value: None,
            boot_source: None,
            skip_gc_on_suspend: false,
        })
    }

    pub(crate) fn set_retain_root_vm_value(&mut self, retain: bool) {
        self.retain_root_vm_value = retain;
    }

    pub(crate) fn take_root_vm_value_id(&mut self) -> Option<HeapId> {
        match self.last_root_vm_value.take() {
            Some(VmValue::Reference(id)) => Some(id),
            _ => None,
        }
    }

    /// Prefix all non-prelude functions from the completed bootstrap program
    /// with [`BOOT_FUNCTION_PREFIX`] (in the function table, in heap closures
    /// and metadata, and in every suspended frame that resumes into bootstrap
    /// code), register `boot_obj_id` in `required` and `globalThis[module_name]`,
    /// and clear transient bootstrap state so the resulting `Runtime` can be
    /// cloned across invocations. A bootstrap can be finalized only once.
    ///
    /// Finalizing is all-or-nothing: every step that can fail runs before the
    /// first one that cannot be undone (the rename, `boot_source`, `required`),
    /// so a rejected finalize leaves the bootstrap unfinalized and a mount on
    /// it is still refused, instead of looking finalized while half renamed.
    pub(crate) fn finalize_bootstrap_snapshot(
        &mut self,
        module_name: &str,
        boot_obj_id: HeapId,
    ) -> Result<()> {
        // Finalizing twice would prefix every bootstrap function a second time
        // and orphan the closures already renamed once.
        ensure!(
            self.boot_source.is_none(),
            "bootstrap for module '{module_name}' is already finalized"
        );
        self.heap.get(boot_obj_id).with_context(|| {
            format!("bootstrap export object for module '{module_name}' is not on the heap")
        })?;
        // `globalThis[module_name]` is the only fallible publication step: the
        // bootstrap may have frozen `globalThis`, made the name read-only or an
        // accessor, or left no heap headroom for the new property.
        self.expose_bootstrap_global(module_name, boot_obj_id)?;

        let renamed: BTreeSet<String> = self
            .program
            .functions
            .keys()
            .filter(|id| !id.starts_with("$$"))
            .cloned()
            .collect();

        let old_functions = std::mem::take(&mut self.program.functions);
        for (id, mut func) in old_functions {
            if renamed.contains(&id) {
                for inst in &mut func.code {
                    rewrite_op_fn_ids(&mut inst.op, &renamed, BOOT_FUNCTION_PREFIX);
                }
                self.program
                    .functions
                    .insert(format!("{BOOT_FUNCTION_PREFIX}{id}"), func);
            } else {
                self.program.functions.insert(id, func);
            }
        }
        // Every place that names a bootstrap function by id must follow the
        // rename: closures and per-function metadata on the heap, and the
        // suspended frames that resume into bootstrap code later (generators
        // paused at a `yield`, async functions paused at an `await` on a
        // promise the user phase settles, and pending `.then` reactions).
        self.heap
            .rename_closures_and_metadata(&renamed, BOOT_FUNCTION_PREFIX);
        self.rename_suspended_boot_frames(&renamed);
        self.boot_source = Some(std::mem::take(&mut self.program.source));

        // Live module cache: `require(module_name)` and `import ... from "<module_name>"`.
        self.required.insert(module_name.to_owned(), boot_obj_id);

        // Transient execution state of the finished bootstrap phase.
        self.frames.clear();
        self.module_env = None;
        self.retain_root_vm_value = false;
        self.last_root_vm_value = None;
        self.root_result = None;
        self.finished = false;
        self.result = Value::Null;
        self.error = None;
        self.pending = None;
        // The job queue (and the bookkeeping each queued job owns) is drained
        // before the bootstrap returns. Reactions and suspended coroutines are
        // not transient: they hang off promises still pending on the heap, and
        // the user phase may settle those promises, so they are kept (renamed
        // above) instead of being silently dropped.
        self.promises.clear_pending_jobs();
        self.microtasks.clear();
        self.forwarding.clear();
        self.adopting.clear();
        self.async_promises.clear();
        self.throw_sites.clear();
        self.async_actions.clear();
        self.active_async_action = None;
        self.active_reaction = None;
        self.active_async_batch.clear();
        self.inflight_async.clear();
        self.loop_guard.clear();
        self.line_instructions.clear();
        self.logs.clear();
        self.log_bytes = 0;
        self.rejected_console = None;
        // `skip_gc_on_suspend` is the embedding host's GC policy, not
        // bootstrap state, so it is deliberately left as the host set it.
        Ok(())
    }

    /// Publish the bootstrap export as `globalThis[module_name]` with ordinary
    /// assignment semantics, so a bootstrap that froze `globalThis` or made the
    /// name read-only gets the same `TypeError` a script assignment would.
    fn expose_bootstrap_global(&mut self, module_name: &str, boot_obj_id: HeapId) -> Result<()> {
        self.heap.initialize_intrinsics()?;
        let Some(VmValue::Reference(global_id)) = self.heap.intrinsic("globalThis") else {
            bail!("globalThis is not initialized; cannot expose bootstrap module '{module_name}'");
        };
        self.heap
            .set_property(global_id, module_name.to_owned(), VmValue::Reference(boot_obj_id))
            .with_context(|| {
                format!("cannot expose bootstrap module '{module_name}' as globalThis.{module_name}")
            })
    }

    /// Rename the function ids of frames suspended inside the bootstrap, which
    /// live outside `self.frames`: paused generators, async continuations
    /// waiting on a pending promise, and the call sites pending reactions
    /// attribute their work to.
    fn rename_suspended_boot_frames(&mut self, renamed: &BTreeSet<String>) {
        let generator_frames = self
            .heap
            .generators
            .values_mut()
            .flat_map(|generator| generator.suspended_frames_mut().iter_mut());
        let coroutine_frames = self
            .continuations
            .values_mut()
            .flat_map(|coroutine| coroutine.frames.iter_mut());
        for frame in generator_frames.chain(coroutine_frames) {
            rename_boot_function_id(&mut frame.function, renamed);
            if let Some((function, _)) = &mut frame.work_origin {
                rename_boot_function_id(function, renamed);
            }
        }
        for reaction in self.reactions.values_mut() {
            if let Some((function, _)) = &mut reaction.work_origin {
                rename_boot_function_id(function, renamed);
            }
        }
    }

    /// Mount `user_program` onto a finalized (or freshly cloned) bootstrap
    /// `Runtime` with independent 1-based source locations and a fresh
    /// per-call instruction budget. Heap limit, PRNG position and clock are
    /// inherited from the bootstrap, which ran (or was snapshotted) under the
    /// same `config`, so `Math.random()` continues exactly where the
    /// bootstrap left it, as in an uncached run.
    pub(crate) fn mount_user_on_bootstrap(
        &mut self,
        module_name: &str,
        boot_obj_id: HeapId,
        user_program: Program,
        config: &crate::CadVmConfig,
    ) -> Result<()> {
        // Validate before touching `self`, so a rejected mount leaves the
        // finalized bootstrap exactly as it was.
        ensure!(
            self.boot_source.is_some(),
            "bootstrap for module '{module_name}' must be finalized before mounting user code"
        );
        if let Some(id) = user_program
            .functions
            .keys()
            .find(|id| id.starts_with(BOOT_FUNCTION_PREFIX))
        {
            bail!(
                "SyntaxError: function '{id}' uses the prefix '{BOOT_FUNCTION_PREFIX}' reserved for module bootstrap code"
            );
        }
        // Read before `user_program` is taken apart below.
        let commonjs = user_program.commonjs;
        self.program.source = user_program.source;

        let mut user_hoisted = Vec::new();
        for (id, func) in user_program.functions {
            if id.starts_with("$$") && self.program.functions.contains_key(&id) {
                continue;
            }
            if !func.module && !id.contains('/') && !id.starts_with("$$") {
                user_hoisted.push(id.clone());
            }
            self.heap.register_function_length(&id, func.length);
            self.heap.register_constructor(&id, func.constructable);
            self.heap
                .register_generator(&id, func.is_generator, func.is_async);
            self.program.functions.insert(id, func);
        }

        // Outer global scope binding for bare `cad.*` / `new cad.Drawing()` that
        // user `const cad = require("cad")` or `import * as cad from "cad"` can shadow.
        let mut global_bindings = BTreeMap::new();
        if super::libraries::identifier(module_name) {
            global_bindings.insert(module_name.to_owned(), VmValue::Reference(boot_obj_id));
        }
        let global_env = self
            .heap
            .new_environment(None, global_bindings, BTreeSet::new())?;
        // A user program the compiler marked `commonjs` (it reads `module` /
        // `exports`, or lowers ESM `export`s into `exports[...]`) gets its own
        // fresh pair between the global scope and its module scope, exactly as
        // `Runtime::new_with_scope` installs it.
        let user_scope = if commonjs {
            Self::commonjs_environment(&mut self.heap, Some(global_env))?
        } else {
            global_env
        };

        let entry_frame = Self::vm_frame(
            &self.program,
            &mut self.heap,
            Some(user_scope),
            super::ENTRY,
            Vec::new(),
            None,
        )?;
        let user_module_env = entry_frame.env.context("entry frame has no scope")?;
        // Hoist prelude `$$*` helpers alongside top-level user functions into
        // `user_module_env` (matching `Runtime::new_with_scope`), because prelude
        // frames invoked via `self.module_env` resolve sibling `$$*` closures here.
        let prelude_hoisted: Vec<String> = self
            .program
            .functions
            .iter()
            .filter(|(id, func)| id.starts_with("$$") && !func.module && !id.contains('/'))
            .map(|(id, _)| id.clone())
            .collect();
        for id in prelude_hoisted.into_iter().chain(user_hoisted) {
            let closure = self.heap.allocate(HeapNode::Closure {
                function: id.clone(),
                environment: user_module_env,
            })?;
            self.heap
                .define_binding(user_module_env, &id, VmValue::Reference(closure))?;
        }
        self.module_env = Some(user_module_env);
        self.frames = vec![entry_frame];
        self.loop_guard.clear();
        self.line_instructions.clear();
        self.fuel = config.max_instructions;
        self.segment_limit = config.max_instructions;
        self.total_instructions = 0;
        self.heap.reset_gc_runs();
        Ok(())
    }

    pub fn new_with_config(
        program: Program,
        entry: &str,
        args: Vec<Value>,
        config: &crate::CadVmConfig,
    ) -> Result<Self> {
        let mut rt = Self::new(program, entry, args)?;
        rt.fuel = config.max_instructions;
        rt.segment_limit = config.max_instructions;
        rt.heap
            .set_limits(config.max_heap_bytes, config.random_seed, config.fixed_now_ms);
        Ok(rt)
    }
    /// Virtual calls become durable AI task scopes; ordinary calls use frames.
    pub fn task_program(program: Program, entry: &str, args: Vec<Value>) -> Result<Self> {
        let mut runtime = Self::new(program, entry, args)?;
        runtime.scoped_calls = true;
        Ok(runtime)
    }
    pub fn task_program_with_scope(
        program: Program,
        entry: &str,
        args: Vec<Value>,
        inherited_scope: BTreeMap<String, Value>,
    ) -> Result<Self> {
        let mut runtime = Self::new_with_scope(program, entry, args, inherited_scope)?;
        runtime.scoped_calls = true;
        Ok(runtime)
    }

    /// Create an empty persistent REPL frame. The first appended segment is
    /// compiled into the same module environment.
    pub fn new_repl(libraries: super::libraries::Libraries) -> Result<Self> {
        Self::new_repl_with_scope(libraries, BTreeMap::new())
    }

    /// Create a persistent REPL frame pre-populated with explicit parameters /
    /// `@uses` captured bindings (used for `@virtual` child frames; main turns
    /// pass an empty map so every user turn starts with a clean VM).
    pub fn new_repl_with_scope(
        libraries: super::libraries::Libraries,
        initial_bindings: BTreeMap<String, Value>,
    ) -> Result<Self> {
        let program = super::compiler::compile_segment(
            "",
            "__repl_bootstrap",
            libraries.clone(),
            BTreeSet::new(),
        )?;
        let mut runtime = Self::new(program, "__repl_bootstrap", Vec::new())?;
        runtime.scoped_calls = true;
        runtime.unbounded_instructions = true;
        runtime.install_static_libraries(&libraries)?;
        if let Some(environment) = runtime.module_env {
            for (name, json_val) in initial_bindings {
                if super::libraries::identifier(&name) {
                    let vm_val = runtime.heap.from_json(&json_val)?;
                    runtime.heap.define_binding(environment, &name, vm_val)?;
                }
            }
        }
        runtime.frames.clear();
        runtime.finished = true;
        runtime.result = Value::Null;
        Ok(runtime)
    }

    /// Context-as-code starts with the host namespaces already bound in the
    /// module environment. The values are native method objects, so calls
    /// still become the ordinary permission-checked `Action::Tool` effects.
    pub fn install_static_libraries(
        &mut self,
        libraries: &super::libraries::Libraries,
    ) -> Result<()> {
        let environment = self.module_env.context("REPL module environment is missing")?;
        for (library, methods) in libraries {
            if !super::libraries::identifier(library) {
                continue;
            }
            let mut properties = methods
                .iter()
                .map(|(method, tool)| {
                    self.heap
                        .native(&format!("tool:{tool}"))
                        .map(|native| (method.clone(), VmValue::Reference(native)))
                })
                .collect::<Result<Vec<_>>>()?;
            if !methods.is_empty() && !properties.iter().any(|(existing, _)| existing == "promises") {
                let async_properties = methods
                    .iter()
                    .map(|(method, tool)| {
                        self.heap
                            .native(&format!("tool:async-tool:{tool}"))
                            .map(|native| (method.clone(), VmValue::Reference(native)))
                    })
                    .collect::<Result<Vec<_>>>()?;
                let promises_obj = self
                    .heap
                    .allocate(super::heap::HeapNode::Object(async_properties))?;
                properties.push(("promises".to_owned(), VmValue::Reference(promises_obj)));
            }
            if library == "host" {
                for js_method in ["context", "tools"] {
                    if !properties.iter().any(|(existing, _)| existing == js_method) {
                        let native = self.heap.native(&format!("library:host:{js_method}"))?;
                        properties.push((js_method.to_owned(), VmValue::Reference(native)));
                    }
                }
            }
            if let Some(&existing_obj) = self.builtin_namespaces.get(library) {
                if self.heap.lookup_binding(environment, library).ok()
                    == Some(VmValue::Reference(existing_obj))
                {
                    for (method, value) in properties {
                        self.heap.raw_set_property(existing_obj, method, value)?;
                    }
                    continue;
                }
            }
            let object = self.heap.allocate(super::heap::HeapNode::Object(properties))?;
            if self.heap.binding_names(environment)?.iter().any(|existing| existing == library) {
                continue;
            }
            self.heap.define_binding(
                environment,
                library,
                VmValue::Reference(object),
            )?;
            self.builtin_namespaces.insert(library.clone(), object);
        }
        // Install the built-in `buf` RAM-disk namespace (`buf.read`, `buf.list`, etc.)
        // unless a user variable or host library already claimed the `buf` identifier.
        if !libraries.contains_key("buf") {
            let buf_methods = ["read", "has", "list", "info", "slice", "set", "delete"];
            let mut props = Vec::with_capacity(buf_methods.len());
            for method in buf_methods {
                let native = self.heap.native(&format!("buf.{method}"))?;
                props.push((method.to_owned(), VmValue::Reference(native)));
            }
            let mut updated = false;
            if let Some(&existing_obj) = self.builtin_namespaces.get("buf") {
                if self.heap.lookup_binding(environment, "buf").ok()
                    == Some(VmValue::Reference(existing_obj))
                {
                    for (method, value) in &props {
                        self.heap.raw_set_property(existing_obj, method.clone(), value.clone())?;
                    }
                    updated = true;
                }
            }
            if !updated && !self.heap.binding_names(environment)?.iter().any(|existing| existing == "buf") {
                let object = self.heap.allocate(super::heap::HeapNode::Object(props))?;
                self.heap.define_binding(environment, "buf", VmValue::Reference(object))?;
                self.builtin_namespaces.insert("buf".to_owned(), object);
            }
        }
        Ok(())
    }

    /// Compile and install one top-level code segment onto the live module
    /// environment without advancing execution yet (caller drives `next()` or
    /// `next_concurrent()`). Compilation errors leave the live VM untouched.
    pub fn prepare_segment(
        &mut self,
        source: &str,
        libraries: super::libraries::Libraries,
        is_virtual_leaf: bool,
    ) -> Result<String> {
        ensure!(!source.trim().is_empty(), "code segment must not be empty");
        ensure!(self.pending.is_none(), "cannot append while a host action is pending");
        let environment = self.module_env.context("REPL module environment is missing")?;
        let external_names = self.heap.binding_names(environment)?.into_iter().collect::<BTreeSet<_>>();
        let entry = format!("__segment_{}", self.next_segment.saturating_add(1));
        let mut segment = super::compiler::compile_segment(source, &entry, libraries, external_names)?;
        if is_virtual_leaf && segment.functions.values().any(|fn_def| fn_def.virtual_task) {
            anyhow::bail!(
                "VIRTUAL_LAYER_LIMIT: @virtual functions are single-layer terminal helpers and cannot declare nested @virtual or @module functions"
            );
        }
        let function = segment.functions.remove(&entry).context("compiled segment entry missing")?;

        let mut new_top_level_functions = Vec::new();
        for (id, mut fn_def) in segment.functions {
            if id.starts_with("$$") {
                continue;
            }
            if fn_def.virtual_task {
                for req_lib in self.required.keys() {
                    if !fn_def.leaf_libraries.contains(req_lib) {
                        fn_def.leaf_libraries.push(req_lib.clone());
                    }
                }
            }
            if !id.contains('/') && !fn_def.module {
                new_top_level_functions.push(id.clone());
            }
            self.heap.register_function_length(&id, fn_def.length);
            self.heap.register_constructor(&id, fn_def.constructable);
            self.heap.register_generator(&id, fn_def.is_generator, fn_def.is_async);
            self.program.functions.insert(id, fn_def);
        }

        let mut rollback = BTreeMap::new();
        for name in &function.vars {
            let _ = self.heap.declare_segment_binding(environment, name, false)?;
        }
        for name in &function.lexical {
            let prev = self.heap.declare_segment_binding(environment, name, true)?;
            rollback.insert(name.clone(), prev);
        }
        let _ = self.heap.declare_segment_binding(environment, "$_", false)?;
        self.heap.define_binding(environment, "\0explicit_return", VmValue::Boolean(false))?;
        self.heap.define_binding(environment, "\0has_last_expr", VmValue::Boolean(false))?;
        let sinks_arr = self.heap.allocate(super::heap::HeapNode::Array(Vec::new()))?;
        self.heap.define_binding(environment, "\0expr_sinks", VmValue::Reference(sinks_arr))?;

        // Allocate closures only for functions newly declared in this segment so
        // existing closures keep referential identity (`fn === fn`).
        for id in new_top_level_functions {
            let closure = self.heap.allocate(super::heap::HeapNode::Closure {
                function: id.clone(),
                environment,
            })?;
            self.heap.define_binding(environment, &id, super::heap::VmValue::Reference(closure))?;
            self.builtin_namespaces.remove(&id);
        }
        for name in function.vars.iter().chain(function.lexical.iter()) {
            if !matches!(
                name.as_str(),
                "$_" | "\0explicit_return" | "\0has_last_expr" | "\0expr_sinks"
            ) {
                self.builtin_namespaces.remove(name);
            }
        }

        self.program.functions.insert(entry.clone(), function);
        if !self.program.source.is_empty() {
            self.program.source.push('\n');
        }
        self.program.source.push_str(source);

        // Clean any leftover queues from an earlier aborted segment before starting.
        self.frames.clear();
        self.promises.clear_pending_jobs();
        self.microtasks.clear();
        self.forwarding.clear();
        self.adopting.clear();
        self.reactions.clear();
        self.async_promises.clear();
        self.throw_sites.clear();
        self.async_actions.clear();
        self.active_async_action = None;
        self.active_reaction = None;
        self.active_async_batch.clear();
        self.inflight_async.clear();
        self.pending = None;
        self.finished = false;
        self.result = Value::Null;
        self.error = None;
        self.root_result = None;
        self.rejected_console = None;
        self.refresh_instruction_segment();
        self.loop_guard.clear();
        self.next_segment = self.next_segment.saturating_add(1);
        self.active_segment_rollback = rollback;
        self.frames.push(Frame {
            function: entry.clone(),
            pc: 0,
            locals: BTreeMap::new(),
            vm_locals: Some(BTreeMap::new()),
            env: Some(environment),
            destination: None,
            handlers: Vec::new(),
            handler_envs: Vec::new(),
            completion: None,
            executor: None,
            origin: Vec::new(),
            task_callback: false,
            constructed: None,
            diagnostic_at: None,
            work_origin: None,
            derived_env: None,
            super_env: None,
            generator: None,
            generator_function: None,
        });
        Ok(entry)
    }

    /// Append and execute one top-level code segment in the live module
    /// environment. Host actions and suspensions use the ordinary Runtime ABI.
    pub fn append_segment(
        &mut self,
        source: &str,
        libraries: super::libraries::Libraries,
        allow_return: bool,
    ) -> Result<State> {
        self.prepare_segment(source, libraries, allow_return)?;
        Ok(self.next())
    }

    pub fn segment_returned_explicitly(&self) -> bool {
        self.module_env
            .and_then(|env| self.heap.lookup_binding(env, "\0explicit_return").ok())
            == Some(VmValue::Boolean(true))
    }
    /// Return values of all top-level bare query expressions evaluated in the
    /// latest segment (e.g. `ppF.slice(280,305); shellF.slice(780,825);`),
    /// omitting `undefined` results.
    pub fn segment_expr_sinks(&self) -> Vec<Value> {
        let Some(env) = self.module_env else {
            return Vec::new();
        };
        let Ok(VmValue::Reference(id)) = self.heap.lookup_binding(env, "\0expr_sinks") else {
            return Vec::new();
        };
        let Ok(super::heap::HeapNode::Array(items)) = self.heap.get(id) else {
            return Vec::new();
        };
        items
            .iter()
            .filter(|v| !self.heap.json_absent(v))
            .filter_map(|v| self.heap.to_json(v).ok())
            .collect()
    }

    fn is_user_visible_binding(&self, environment: HeapId, name: &str, value: &VmValue) -> bool {
        if name.starts_with("$$")
            || name.starts_with('\0')
            || name.starts_with("$temp")
            || matches!(name, "this" | "arguments")
        {
            return false;
        }
        if let Some(builtin_id) = self.builtin_namespaces.get(name) {
            if value == &VmValue::Reference(*builtin_id) {
                return false;
            }
        }
        let _ = environment;
        true
    }

    /// Compact fingerprints of live user-defined module bindings, used to split
    /// `last_step_bindings` (new/modified) from `older_locals` (unchanged).
    pub fn user_binding_fingerprints(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let Some(environment) = self.module_env else { return out };
        for (name, value) in self.heap.initialized_bindings(environment).unwrap_or_default() {
            if name == "$_" || !self.is_user_visible_binding(environment, &name, &value) {
                continue;
            }
            let fp = match &value {
                VmValue::Reference(id) => format!("ref:{id:?}:{}", super::js_value::inspect_older_binding(&self.heap, &value)),
                _ => super::js_value::inspect_older_binding(&self.heap, &value),
            };
            out.insert(name, fp);
        }
        out
    }


    pub fn logs_len(&self) -> usize {
        self.logs.len()
    }

    pub fn logs_since(&self, start: usize) -> Vec<String> {
        self.logs.get(start..).map(|s| s.to_vec()).unwrap_or_default()
    }
}

/// Give a bootstrap function id its [`BOOT_FUNCTION_PREFIX`], exactly once.
fn rename_boot_function_id(id: &mut String, renamed: &BTreeSet<String>) {
    if renamed.contains(id.as_str()) {
        *id = format!("{BOOT_FUNCTION_PREFIX}{id}");
    }
}

fn rewrite_op_fn_ids(op: &mut Op, renamed: &BTreeSet<String>, prefix: &str) {
    match op {
        Op::Set(_, expr)
        | Op::Declare(_, expr)
        | Op::Return(expr)
        | Op::Branch(expr, _)
        | Op::Throw(expr) => rewrite_expr_fn_ids(expr, renamed, prefix),
        Op::SetMember { object, key, value } => {
            rewrite_expr_fn_ids(object, renamed, prefix);
            rewrite_expr_fn_ids(key, renamed, prefix);
            rewrite_expr_fn_ids(value, renamed, prefix);
        }
        Op::Effect(_, effect) => rewrite_effect_fn_ids(effect, renamed, prefix),
        Op::Append { items, .. } => {
            for item in items {
                rewrite_expr_fn_ids(item, renamed, prefix);
            }
        }
        Op::Await { value, .. } | Op::Yield { value, .. } => rewrite_expr_fn_ids(value, renamed, prefix),
        Op::EnterScope(_)
        | Op::EnterFunctionBody
        | Op::LeaveScope
        | Op::CopyScope
        | Op::GeneratorStart
        | Op::Jump(_)
        | Op::ForNext { .. }
        | Op::Catch { .. }
        | Op::EndCatch => {}
    }
}

fn rewrite_effect_fn_ids(effect: &mut Effect, renamed: &BTreeSet<String>, prefix: &str) {
    match effect {
        Effect::Invoke(inv) | Effect::Construct(inv) => {
            rewrite_expr_fn_ids(&mut inv.callee, renamed, prefix);
            rewrite_expr_fn_ids(&mut inv.receiver, renamed, prefix);
            rewrite_expr_fn_ids(&mut inv.args, renamed, prefix);
            if let Some(label) = &mut inv.label {
                rewrite_expr_fn_ids(label, renamed, prefix);
            }
        }
        Effect::PromiseCreate { value, .. } => rewrite_expr_fn_ids(value, renamed, prefix),
        Effect::PromiseConstruct { executor } => rewrite_expr_fn_ids(executor, renamed, prefix),
        Effect::Require(_) => {}
        Effect::RequireValue(value) => rewrite_expr_fn_ids(value, renamed, prefix),
        Effect::Tool(_, args) => {
            for arg in args {
                rewrite_expr_fn_ids(arg, renamed, prefix);
            }
        }
        Effect::Call(name, args) => {
            if renamed.contains(name.as_str()) {
                *name = format!("{prefix}{name}");
            }
            for arg in args {
                rewrite_expr_fn_ids(arg, renamed, prefix);
            }
        }
        Effect::Dynamic { callee, args } => {
            rewrite_expr_fn_ids(callee, renamed, prefix);
            for arg in args {
                rewrite_expr_fn_ids(arg, renamed, prefix);
            }
        }
        Effect::Apply { callee, args } => {
            rewrite_expr_fn_ids(callee, renamed, prefix);
            rewrite_expr_fn_ids(args, renamed, prefix);
        }
        Effect::DynamicMethodApply {
            receiver,
            name,
            args,
        } => {
            rewrite_expr_fn_ids(receiver, renamed, prefix);
            rewrite_expr_fn_ids(name, renamed, prefix);
            rewrite_expr_fn_ids(args, renamed, prefix);
        }
        Effect::MethodApply { receiver, args, .. } => {
            rewrite_expr_fn_ids(receiver, renamed, prefix);
            rewrite_expr_fn_ids(args, renamed, prefix);
        }
        Effect::Method { receiver, args, .. } => {
            rewrite_expr_fn_ids(receiver, renamed, prefix);
            for arg in args {
                rewrite_expr_fn_ids(arg, renamed, prefix);
            }
        }
    }
}

fn rewrite_expr_fn_ids(expr: &mut Expr, renamed: &BTreeSet<String>, prefix: &str) {
    match expr {
        Expr::Function(id) => {
            if renamed.contains(id.as_str()) {
                *id = format!("{prefix}{id}");
            }
        }
        Expr::Array(items)
        | Expr::NodeBuiltin(_, items)
        | Expr::Template(items)
        | Expr::RegExp(items) => {
            for item in items {
                rewrite_expr_fn_ids(item, renamed, prefix);
            }
        }
        Expr::Object(fields) => {
            for (_, value) in fields {
                rewrite_expr_fn_ids(value, renamed, prefix);
            }
        }
        Expr::Member(a, b) | Expr::Binary(_, a, b) => {
            rewrite_expr_fn_ids(a, renamed, prefix);
            rewrite_expr_fn_ids(b, renamed, prefix);
        }
        Expr::Unary(_, a) | Expr::Stringify(a) | Expr::ParseJson(a) => {
            rewrite_expr_fn_ids(a, renamed, prefix);
        }
        Expr::Conditional(a, b, c) => {
            rewrite_expr_fn_ids(a, renamed, prefix);
            rewrite_expr_fn_ids(b, renamed, prefix);
            rewrite_expr_fn_ids(c, renamed, prefix);
        }
        Expr::StringMethod(receiver, _, args) => {
            rewrite_expr_fn_ids(receiver, renamed, prefix);
            for arg in args {
                rewrite_expr_fn_ids(arg, renamed, prefix);
            }
        }
        Expr::Undefined
        | Expr::Value(_)
        | Expr::Utf16(_)
        | Expr::Variable(_)
        | Expr::Native(_)
        | Expr::Intrinsic(_) => {}
    }
}
