//! Serializable identity-bearing values and lexical environments for the
//! JavaScript-subset interpreter. Closures are not yet connected to execution.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
#[path="js_prototypes.rs"]
mod prototypes;
#[path="js_descriptors.rs"]
mod descriptors;
use descriptors::PropertyMeta;
#[path="js_symbols.rs"]
mod symbols;
#[path="js_classes.rs"]
mod class_support;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JsonExportMode {
    Strict,
    Diagnostic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(super) struct HeapId(u64);

/// IEEE-754 bits are stored directly so non-finite values and signed zero
/// survive snapshots independently of JSON's number representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct JsNumber(u64);

impl JsNumber {
    pub(super) fn new(value: f64) -> Self {
        Self(value.to_bits())
    }
    pub(super) fn get(self) -> f64 {
        f64::from_bits(self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum VmValue {
    Undefined,
    Symbol(u64),
    Null,
    Boolean(bool),
    Number(JsNumber),
    String(String),
    /// Only ill-formed UTF-16 strings use this variant. Do not replace their
    /// surrogate code units with U+FFFD while evaluating JavaScript.
    Utf16(Vec<u16>),
    Reference(HeapId),
    Promise(super::promise::PromiseId),
}

/// Node growth that always fits before a collection, so a small live heap
/// is not re-marked every few allocations.
const GC_MIN_NODE_GROWTH: usize = 4096;
/// Payload allocated between collections when node growth alone would miss it.
const GC_MIN_PRESSURE: usize = 32 * 1024 * 1024;
const GC_PRESSURE_PER_LIVE_NODE: usize = 64;
/// Shorter strings are covered by the node-growth trigger.
#[allow(dead_code)]
const GC_LARGE_VALUE_BYTES: usize = 1024;

/// `VM_GC_STRESS=1 cargo test agent_program` collects on every heartbeat, so
/// a heap side table or runtime field missing from the roots fails quickly.
#[cfg(test)]
pub(super) fn gc_stress() -> bool {
    static STRESS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *STRESS.get_or_init(|| std::env::var_os("VM_GC_STRESS").is_some())
}

fn value_bytes(value: &VmValue) -> usize {
    match value {
        VmValue::String(text) => text.len(),
        VmValue::Utf16(units) => units.len().saturating_mul(2),
        _ => 0,
    }
}
fn items_bytes(items: &[VmValue]) -> usize {
    items
        .len()
        .saturating_mul(std::mem::size_of::<VmValue>())
        .saturating_add(items.iter().map(value_bytes).sum::<usize>())
}
fn map_entry_bytes(key: &str, value: &VmValue) -> usize {
    std::mem::size_of::<(String, VmValue)>()
        .saturating_add(key.len())
        .saturating_add(value_bytes(value))
}
fn collection_entry_bytes(key: &VmValue, value: &VmValue) -> usize {
    std::mem::size_of::<Option<(VmValue, VmValue)>>()
        .saturating_add(value_bytes(key))
        .saturating_add(value_bytes(value))
}
fn node_bytes(node: &HeapNode) -> usize {
    match node {
        HeapNode::Array(values) => items_bytes(values),
        HeapNode::Object(properties) => properties
            .iter()
            .map(|(k, v)| map_entry_bytes(k, v))
            .sum(),
        HeapNode::Collection(c) => c
            .entries
            .iter()
            .map(|e| match e {
                Some((k, v)) => collection_entry_bytes(k, v),
                None => std::mem::size_of::<Option<(VmValue, VmValue)>>(),
            })
            .sum(),
        HeapNode::Environment { bindings, .. } => bindings
            .iter()
            .map(|(k, v)| map_entry_bytes(k, v))
            .sum(),
        _ => 0,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum HeapNode {
    Object(#[serde(deserialize_with = "deserialize_properties")] Vec<(String, VmValue)>),
    Array(Vec<VmValue>),
    Collection(super::js_collections::Collection),
    Iterator(super::js_collections::IteratorState),
    Environment {
        parent: Option<HeapId>,
        bindings: BTreeMap<String, VmValue>,
        /// let/const names still in their temporal dead zone.
        #[serde(default)]
        uninitialized: BTreeSet<String>,
    },
    Closure {
        function: String,
        environment: HeapId,
    },
    BoundFunction { target: VmValue, receiver: VmValue, args: Vec<VmValue>, name: String, length: usize },
    /// Promise identity and reactions reside on the serialized heap.
    Promise {
        outcome: Option<super::promise::Outcome>,
        reactions: Vec<super::promise::ContinuationId>,
        handled: bool,
    },
    /// The shared already-resolved flag for a constructor's resolve/reject pair.
    PromiseCapability { promise: HeapId, resolved: bool },
    PromiseResolver { capability: HeapId, reject: bool },
    /// A built-in function or tool used as a value.
    Native(String),
}

fn deserialize_properties<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<(String, VmValue)>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Properties {
        Ordered(Vec<(String, VmValue)>),
        Legacy(BTreeMap<String, VmValue>),
    }
    Ok(match Properties::deserialize(deserializer)? {
        Properties::Ordered(values) => values,
        Properties::Legacy(values) => values.into_iter().collect(),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum PrivateElement {
    Field(VmValue),
    Method(VmValue),
    Accessor { get: VmValue, set: VmValue },
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Heap {
    #[serde(default)]
    private_symbols: BTreeSet<u64>,
    #[serde(default)]
    private_elements: BTreeMap<HeapId, BTreeMap<String, PrivateElement>>,
    #[serde(default)]
    class_initializers: BTreeMap<HeapId, VmValue>,
    #[serde(default)]
    class_constructors: BTreeMap<HeapId,bool>,
    #[serde(default)]
    readonly_bindings: BTreeMap<HeapId,BTreeSet<String>>,
    #[serde(default)]
    method_homes: BTreeMap<HeapId,HeapId>,
    next_id: u64,
    nodes: BTreeMap<HeapId, HeapNode>,
    /// Collection schedule. Derived after the first collection, so it is
    /// never persisted and a restored heap simply collects once.
    #[serde(skip)]
    gc_live_nodes: usize,
    #[serde(skip)]
    gc_next_nodes: usize,
    #[serde(skip)]
    gc_pressure: usize,
    #[serde(skip)]
    gc_pressure_limit: usize,
    #[serde(default)]
    array_holes: BTreeMap<HeapId, BTreeSet<usize>>,
    /// Objects created by a built-in constructor such as Error keep their
    /// class here, outside their enumerable properties.
    #[serde(default)]
    classes: BTreeMap<HeapId, String>,
    /// One node per built-in function value, so `String === String`.
    #[serde(default)]
    natives: BTreeMap<String, HeapId>,
    #[serde(default)]
    // Also stores collection/iterator own properties; preserve the serialized
    // field name for existing array snapshots.
    array_properties: BTreeMap<HeapId, Vec<(String, VmValue)>>,
    #[serde(default)]
    frozen: BTreeSet<HeapId>,
    /// Date's internal time value is not an enumerable JavaScript property.
    #[serde(default)]
    dates: BTreeMap<HeapId, JsNumber>,
    #[serde(default)]
    function_lengths: BTreeMap<String, usize>,
    #[serde(default)]
    prototypes: BTreeMap<HeapId, Option<HeapId>>,
    #[serde(default)]
    intrinsics: BTreeMap<String, HeapId>,
    #[serde(default)]
    non_enumerable: BTreeMap<HeapId, BTreeSet<String>>,
    #[serde(default)]
    builtin_getters: BTreeMap<HeapId, BTreeMap<String,String>>,
    #[serde(default)]
    boxed: BTreeMap<HeapId, VmValue>,
    #[serde(default)]
    constructable: BTreeSet<String>,
    #[serde(default)]
    pub(crate) generators: BTreeMap<HeapId, super::runtime::Generator>,
    #[serde(default)]
    pub(crate) generator_functions: BTreeSet<String>,
    #[serde(default)]
    pub(crate) async_generator_functions: BTreeSet<String>,
    #[serde(default)]
    realm_ready: bool,
    #[serde(default)]
    descriptors: BTreeMap<HeapId,BTreeMap<String,PropertyMeta>>,
    #[serde(default)]
    deleted_properties: BTreeMap<HeapId,BTreeSet<String>>,
    #[serde(default)]
    non_extensible: BTreeSet<HeapId>,
    #[serde(default)]
    next_symbol:u64,
    #[serde(default)]
    symbols:BTreeMap<u64,Option<VmValue>>,
    #[serde(default)]
    symbol_registry:Vec<(Vec<u16>,u64)>,
    #[serde(default)]
    well_known_symbols:BTreeMap<String,u64>,
    #[serde(default)]
    max_heap_bytes: usize,
    #[serde(default)]
    heap_bytes_estimate: usize,
    #[serde(default)]
    heap_bytes_peak: usize,
    #[serde(default)]
    gc_runs: u64,
    #[serde(default)]
    prng_state: u64,
    #[serde(default)]
    fixed_now_ms: i64,
}

#[allow(dead_code)]
impl Heap {
    pub(super) fn set_limits(&mut self, max_heap_bytes: usize, random_seed: u64, fixed_now_ms: i64) {
        self.max_heap_bytes = max_heap_bytes;
        self.prng_state = if random_seed == 0 {
            crate::DEFAULT_RANDOM_SEED
        } else {
            random_seed
        };
        self.fixed_now_ms = fixed_now_ms;
    }

    pub(super) fn heap_bytes_peak(&self) -> usize {
        self.heap_bytes_peak
    }

    pub(super) fn gc_runs(&self) -> u64 {
        self.gc_runs
    }

    pub(super) fn reset_gc_runs(&mut self) {
        self.gc_runs = 0;
    }

    pub(super) fn now_ms(&self) -> i64 {
        self.fixed_now_ms
    }

    pub(super) fn next_random(&mut self) -> f64 {
        let mut x = if self.prng_state == 0 {
            crate::DEFAULT_RANDOM_SEED
        } else {
            self.prng_state
        };
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.prng_state = x;
        ((x >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    pub(super) fn register_function_length(&mut self, id: &str, length: usize) {self.function_lengths.insert(id.into(),length);}
    pub(super) fn rename_closures_and_metadata(&mut self, renamed: &BTreeSet<String>, prefix: &str) {
        for node in self.nodes.values_mut() {
            if let HeapNode::Closure { function, .. } = node {
                if renamed.contains(function) {
                    *function = format!("{prefix}{function}");
                }
            }
        }
        let old_lengths = std::mem::take(&mut self.function_lengths);
        for (id, len) in old_lengths {
            let key = if renamed.contains(&id) {
                format!("{prefix}{id}")
            } else {
                id
            };
            self.function_lengths.insert(key, len);
        }
        let old_ctors = std::mem::take(&mut self.constructable);
        for id in old_ctors {
            let key = if renamed.contains(&id) {
                format!("{prefix}{id}")
            } else {
                id
            };
            self.constructable.insert(key);
        }
        let old_gens = std::mem::take(&mut self.generator_functions);
        for id in old_gens {
            let key = if renamed.contains(&id) { format!("{prefix}{id}") } else { id };
            self.generator_functions.insert(key);
        }
        let old_agens = std::mem::take(&mut self.async_generator_functions);
        for id in old_agens {
            let key = if renamed.contains(&id) { format!("{prefix}{id}") } else { id };
            self.async_generator_functions.insert(key);
        }
    }
    pub(super) fn function_length(&self, id: &str) -> usize {
        self.function_lengths.get(id).copied().unwrap_or_else(||super::js_functions::native_length(id))
    }
    pub(super) fn native_reference(&self,name:&str)->Option<VmValue> {
        self.natives.get(name).copied().map(VmValue::Reference)
    }
    pub(super) fn ensure_json_cloneable(&self,value:&VmValue,seen:&mut BTreeSet<HeapId>)->Result<()> {
        let mut pending=if let VmValue::Reference(id)=value{vec![*id]}else{vec![]};
        while let Some(id)=pending.pop() {
            if !seen.insert(id){continue;}
            let mut visit=|value:&VmValue|if let VmValue::Reference(id)=value{pending.push(*id);};
            match self.get(id)? {
                HeapNode::Collection(_) | HeapNode::Iterator(_)=>bail!("TypeError: structuredClone currently supports JSON values only; collection and iterator cloning is not implemented. Runtime snapshots preserve them in full."),
                HeapNode::Array(values)=>for value in values {visit(value);},
                HeapNode::Object(properties)=>for (_,value) in properties {visit(value);},
                _=>{},
            }
        }
        Ok(())
    }
    /// Import a host JSON value into identity-bearing VM values. Each object
    /// or array becomes its own heap node; JSON itself cannot express aliases.
    pub(super) fn from_json(&mut self, input: &Value) -> Result<VmValue> {
        let first_new_id = self.next_id;
        let result = self.import_json(input, 0);
        if result.is_err() {
            self.nodes.retain(|id, _| id.0 < first_new_id);
            self.next_id = first_new_id;
        }
        result
    }

    fn import_json(&mut self, input: &Value, depth: usize) -> Result<VmValue> {
        if depth > 128 {
            bail!("JSON value exceeds maximum nesting depth");
        }
        Ok(match input {
            Value::Null => VmValue::Null,
            Value::Bool(value) => VmValue::Boolean(*value),
            Value::Number(value) => VmValue::Number(JsNumber::new(
                value.as_f64().context("invalid JSON number")?,
            )),
            Value::String(value) => VmValue::String(value.clone()),
            Value::Array(values) => {
                let values = values
                    .iter()
                    .map(|v| self.import_json(v, depth + 1))
                    .collect::<Result<Vec<_>>>()?;
                VmValue::Reference(self.allocate(HeapNode::Array(values))?)
            }
            Value::Object(values) => {
                let mut properties = Vec::new();
                for (key, value) in values {
                    properties.push((Self::string_key(key), self.import_json(value, depth + 1)?));
                }
                VmValue::Reference(self.allocate(HeapNode::Object(properties))?)
            }
        })
    }

    /// Tool arguments and results use JSON. Inside objects and arrays this
    /// follows JSON.stringify: undefined and functions are omitted from
    /// objects and become null in arrays. A cycle, a non-finite number or a
    /// top-level value without a JSON form is an error.
    pub(super) fn to_json(&self, value: &VmValue) -> Result<Value> {
        self.export_json(value, &mut BTreeSet::new(), 0, JsonExportMode::Strict)
    }

    /// Best-effort diagnostic JSON export for uncaught VM error reporting:
    /// preserves object fields (e.g. CoachError `code`/`message`/`detail`) even
    /// when nested values contain non-finite numbers (`NaN`/`Infinity`) or cycles.
    pub(super) fn to_diagnostic_json(&self, value: &VmValue) -> Result<Value> {
        self.export_json(value, &mut BTreeSet::new(), 0, JsonExportMode::Diagnostic)
    }

    /// Values that JSON.stringify leaves out of objects and writes as null in
    /// arrays: undefined and functions.
    pub(super) fn json_absent(&self, value: &VmValue) -> bool {
        match value {
            VmValue::Undefined | VmValue::Symbol(_) => true,
            VmValue::Reference(id) => matches!(
                self.nodes.get(id),
                Some(HeapNode::Closure { .. } | HeapNode::BoundFunction { .. } | HeapNode::Native(_) | HeapNode::PromiseResolver { .. })
            ),
            _ => false,
        }
    }

    /// The function value of a built-in or tool, the same node for every use.
    pub(super) fn native(&mut self, name: &str) -> Result<HeapId> {
        if let Some(id) = self.natives.get(name) {
            return Ok(*id);
        }
        let id = self.allocate(HeapNode::Native(name.to_owned()))?;
        self.natives.insert(name.to_owned(), id);
        Ok(id)
    }

    /// Add an initialized binding to one environment, such as a hoisted function.
    pub(super) fn define_binding(&mut self, environment: HeapId, name: &str, value: VmValue) -> Result<()> {
        self.add_pressure(value_bytes(&value))?;
        let (bindings, uninitialized) = self.environment_mut(environment)?;
        uninitialized.remove(name);
        bindings.insert(name.to_owned(), value);
        Ok(())
    }

    /// Register a lexical name before executing an appended REPL segment.
    /// Existing names are deliberately reused.  The parser still rejects a
    /// duplicate declaration inside one segment, while a later segment gets
    /// the V8-console behaviour of updating the live binding.
    pub(super) fn declare_segment_binding(
        &mut self,
        environment: HeapId,
        name: &str,
        uninitialized: bool,
    ) -> Result<Option<(VmValue, bool)>> {
        let was_readonly = self
            .readonly_bindings
            .get_mut(&environment)
            .is_some_and(|set| set.remove(name));
        let (bindings, dead) = self.environment_mut(environment)?;
        let previous = (!dead.contains(name))
            .then(|| bindings.get(name).cloned().map(|v| (v, was_readonly)))
            .flatten();
        bindings.entry(name.to_owned()).or_insert(VmValue::Undefined);
        if uninitialized {
            dead.insert(name.to_owned());
        } else {
            dead.remove(name);
        }
        Ok(previous)
    }

    /// Remove or restore a binding that remained in its temporal dead zone
    /// after a segment failed.  Previously initialized bindings from earlier
    /// segments are restored intact rather than erased.
    pub(super) fn rollback_segment_binding(
        &mut self,
        environment: HeapId,
        name: &str,
        previous: Option<(VmValue, bool)>,
    ) -> Result<()> {
        let removed_tdz = {
            let (bindings, dead) = self.environment_mut(environment)?;
            if dead.remove(name) {
                match &previous {
                    Some((prev_value, _)) => {
                        bindings.insert(name.to_owned(), prev_value.clone());
                    }
                    None => {
                        bindings.remove(name);
                    }
                }
                true
            } else {
                false
            }
        };
        if removed_tdz {
            if let Some((_, true)) = previous {
                self.readonly_bindings
                    .entry(environment)
                    .or_default()
                    .insert(name.to_owned());
            }
        }
        Ok(())
    }

    fn export_json(
        &self,
        value: &VmValue,
        active: &mut BTreeSet<HeapId>,
        depth: usize,
        mode: JsonExportMode,
    ) -> Result<Value> {
        if depth > 128 {
            return match mode {
                JsonExportMode::Strict => bail!("value exceeds maximum JSON nesting depth"),
                JsonExportMode::Diagnostic => Ok(Value::String("[MaxDepth]".into())),
            };
        }
        Ok(match value {
            VmValue::Symbol(_) => match mode {
                JsonExportMode::Strict => {
                    bail!("symbol cannot cross the JSON host boundary; use String or a data representation")
                }
                JsonExportMode::Diagnostic => Value::String("Symbol".into()),
            },
            VmValue::Undefined => match mode {
                JsonExportMode::Strict => bail!("undefined cannot cross the JSON host boundary"),
                JsonExportMode::Diagnostic => Value::Null,
            },
            VmValue::Null => Value::Null,
            VmValue::Boolean(value) => Value::Bool(*value),
            VmValue::Number(value) => {
                let number = value.get();
                if !number.is_finite() {
                    return match mode {
                        JsonExportMode::Strict => bail!("non-finite number cannot cross the JSON host boundary"),
                        JsonExportMode::Diagnostic => {
                            Ok(Value::String(super::js_value::number_to_string(number)))
                        }
                    };
                }
                super::number_value(number)
            }
            VmValue::String(value) => Value::String(value.clone()),
            VmValue::Utf16(units) => match mode {
                JsonExportMode::Strict => bail!("unpaired UTF-16 surrogate cannot cross the Unicode JSON host boundary; use JSON.stringify to preserve escaped code units"),
                JsonExportMode::Diagnostic => Value::String(String::from_utf16_lossy(units)),
            },
            VmValue::Promise(_) => match mode {
                JsonExportMode::Strict => bail!("promise cannot cross the JSON host boundary"),
                JsonExportMode::Diagnostic => Value::String("[Promise]".into()),
            },
            VmValue::Reference(id) => self.export_json_ref(*id, active, depth, mode)?,
        })
    }

    fn export_json_ref(
        &self,
        id: HeapId,
        active: &mut BTreeSet<HeapId>,
        depth: usize,
        mode: JsonExportMode,
    ) -> Result<Value> {
        if let Some((pattern, flags)) = self.regex_parts(id) {
            return Ok(json!({"$flow_regex": {"pattern": pattern, "flags": flags}}));
        }
        if let Some(value) = self.boxed_value(id).filter(|v| !matches!(v, VmValue::Symbol(_))) {
            return self.export_json(value, active, depth + 1, mode);
        }
        if let Some(ms) = self.date_value(id) {
            return Ok(if ms.is_finite() { Value::String(super::js_date::iso(ms)?) } else { Value::Null });
        }
        if mode == JsonExportMode::Strict {
            for key in self.own_names(id)?.into_iter().filter(|k| !Self::is_symbol_key(k) && self.enumerable(id, k)) {
                ensure!(self.own_descriptor(id, &key)?.is_none_or(|d| d.accessor.is_none()), "TypeError: accessor cannot cross the JSON host boundary; read its value or use JSON.stringify first");
            }
            if let HeapNode::Array(items) = self.get(id)? {
                for i in 0..items.len() {
                    ensure!(self.descriptor_owner(id, &i.to_string())?.is_none_or(|(_, d)| d.accessor.is_none()), "TypeError: accessor cannot cross the JSON host boundary; materialize with Array.from or JSON.stringify first");
                }
            }
        }
        if !active.insert(id) {
            return match mode {
                JsonExportMode::Strict => bail!("cyclic value cannot cross the JSON host boundary"),
                JsonExportMode::Diagnostic => Ok(Value::String("[Circular]".into())),
            };
        }
        let result = match self.get(id)? {
            HeapNode::Object(properties) => {
                let mut output = serde_json::Map::new();
                for (key, item) in properties {
                    if !Self::is_symbol_key(key) && !Self::is_private_key(key) && self.enumerable(id, key) && !self.json_absent(item) {
                        let VmValue::String(key) = self.key_value(key) else { unreachable!() };
                        let exported = if mode == JsonExportMode::Diagnostic
                            && self.own_descriptor(id, &key)?.is_some_and(|d| d.accessor.is_some())
                        {
                            Value::String("[Accessor]".into())
                        } else {
                            self.export_json(item, active, depth + 1, mode)?
                        };
                        output.insert(key, exported);
                    }
                }
                Value::Object(output)
            }
            HeapNode::Collection(_) | HeapNode::Iterator(_) => {
                let mut output = serde_json::Map::new();
                for (key, item) in self.array_properties(id) {
                    if !Self::is_symbol_key(key) && !Self::is_private_key(key) && self.enumerable(id, key) && !self.json_absent(item) {
                        let VmValue::String(key) = self.key_value(key) else { unreachable!() };
                        output.insert(key, self.export_json(item, active, depth + 1, mode)?);
                    }
                }
                Value::Object(output)
            }
            HeapNode::Array(items) => Value::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        if mode == JsonExportMode::Diagnostic
                            && self.descriptor_owner(id, &index.to_string())?.is_some_and(|(_, d)| d.accessor.is_some())
                        {
                            return Ok(Value::String("[Accessor]".into()));
                        }
                        let inherited = if self.array_holes.get(&id).is_some_and(|holes| holes.contains(&index)) {
                            self.lookup_property(id, &index.to_string())?
                        } else {
                            None
                        };
                        let item = inherited.as_ref().unwrap_or(item);
                        if self.json_absent(item)
                            || self.array_holes.get(&id).is_some_and(|holes| holes.contains(&index)) && inherited.is_none()
                        {
                            Ok(Value::Null)
                        } else {
                            self.export_json(item, active, depth + 1, mode)
                        }
                    })
                    .collect::<Result<Vec<_>>>()?,
            ),
            HeapNode::Promise { .. } => match mode {
                JsonExportMode::Strict => bail!("promise cannot cross the JSON host boundary"),
                JsonExportMode::Diagnostic => Value::String("[Promise]".into()),
            },
            HeapNode::Environment { .. } | HeapNode::Closure { .. } | HeapNode::BoundFunction { .. } | HeapNode::Native(_) | HeapNode::PromiseCapability { .. } | HeapNode::PromiseResolver { .. } => match mode {
                JsonExportMode::Strict => bail!("function or environment cannot cross the JSON host boundary"),
                JsonExportMode::Diagnostic => Value::String("[Function]".into()),
            },
        };
        active.remove(&id);
        Ok(result)
    }

    pub(super) fn allocate(&mut self, node: HeapNode) -> Result<HeapId> {
        let id = HeapId(self.next_id);
        self.next_id = self.next_id.checked_add(1).context("heap id exhausted")?;
        let alloc_bytes = node_bytes(&node).saturating_add(64);
        self.add_pressure(alloc_bytes)?;
        self.nodes.insert(id, node);
        self.initialize_node(id)?;
        Ok(id)
    }

    pub(super) fn get(&self, id: HeapId) -> Result<&HeapNode> {
        self.nodes.get(&id).context("unknown heap reference")
    }
    pub(super) fn get_mut(&mut self, id: HeapId) -> Result<&mut HeapNode> {
        self.nodes.get_mut(&id).context("unknown heap reference")
    }

    /// A full mark costs time proportional to the live heap, so collect only
    /// after the heap has grown by about its own size or a lot of payload
    /// bytes were allocated. A few nodes can hold very large arrays or strings.
    pub(super) fn collection_due(&self) -> bool {
        #[cfg(test)]
        if gc_stress() { return true; }
        self.nodes.len() >= self.gc_next_nodes || self.gc_pressure >= self.gc_pressure_limit
    }
    /// Anything allocated since the last collection, for compaction before a snapshot.
    pub(super) fn has_uncollected(&self) -> bool {
        self.nodes.len() > self.gc_live_nodes || self.gc_pressure > 0
    }
    pub(super) fn charge_bytes(&mut self, bytes: usize) -> Result<()> {
        self.add_pressure(bytes)
    }

    pub(super) fn charge_collection_entry(&mut self, key: &VmValue, value: &VmValue) -> Result<()> {
        self.add_pressure(collection_entry_bytes(key, value))
    }

    pub(super) fn charge_value_bytes(&mut self, value: &VmValue) -> Result<()> {
        self.add_pressure(value_bytes(value))
    }

    fn add_pressure(&mut self, bytes: usize) -> Result<()> {
        self.gc_pressure = self.gc_pressure.saturating_add(bytes);
        self.heap_bytes_estimate = self.heap_bytes_estimate.saturating_add(bytes);
        if self.heap_bytes_estimate > self.heap_bytes_peak {
            self.heap_bytes_peak = self.heap_bytes_estimate;
        }
        if self.max_heap_bytes > 0 && self.heap_bytes_estimate > self.max_heap_bytes {
            return Err(anyhow::Error::new(super::runtime::VmLimitError::heap(
                format!(
                    "heap memory limit exceeded ({} bytes > {} bytes)",
                    self.heap_bytes_estimate, self.max_heap_bytes
                ),
            )));
        }
        Ok(())
    }

    /// Reclaim unreachable nodes between instructions, when the interpreter
    /// has no unsaved temporary Rust values on its stack.
    pub(super) fn collect(&mut self, roots: &[VmValue]) -> Result<usize> {
        self.gc_runs = self.gc_runs.saturating_add(1);
        let mut pending = Vec::new();
        for value in roots {
            if let VmValue::Reference(id) = value {
                pending.push(*id);
            }
        }
        // Built-in function values stay interned for the life of the program.
        pending.extend(self.natives.values().copied());
        pending.extend(self.intrinsics.values().copied());
        let mut live = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !live.insert(id) {
                continue;
            }
            pending.extend(self.prototypes.get(&id).copied().flatten());
            pending.extend(self.method_homes.get(&id).copied());
            if let Some(VmValue::Reference(init)) = self.class_initializers.get(&id) { pending.push(*init); }
            if let Some(generator) = self.generators.get(&id) {
                for value in generator.roots() {
                    if let VmValue::Reference(child) = value {
                        pending.push(child);
                    }
                }
            }
            if let Some(elements) = self.private_elements.get(&id) {
                for element in elements.values() {
                    let values = match element {
                        PrivateElement::Field(v) | PrivateElement::Method(v) => vec![v],
                        PrivateElement::Accessor { get, set } => vec![get,set],
                    };
                    pending.extend(values.into_iter().filter_map(|v| if let VmValue::Reference(id)=v {Some(*id)} else {None}));
                }
            }
            if let Some(props)=self.descriptors.get(&id){for d in props.values(){if let Some((g,s))=&d.accessor{for v in [g,s]{if let VmValue::Reference(child)=v{pending.push(*child);}}}}}
            if let Some(VmValue::Reference(value))=self.boxed.get(&id){pending.push(*value);}
            if let Some(properties) = self.array_properties.get(&id) {
                for (_, value) in properties {
                    if let VmValue::Reference(child) = value { pending.push(*child); }
                }
            }
            let mut visit = |value: &VmValue| {
                if let VmValue::Reference(id) = value {
                    pending.push(*id);
                }
            };
            match self.get(id)? {
                HeapNode::Object(properties) => {
                    for (_, value) in properties {
                        visit(value);
                    }
                }
                HeapNode::Array(values) => {
                    for value in values {
                        visit(value);
                    }
                }
                HeapNode::Collection(c)=>for (key,value) in c.entries.iter().flatten(){visit(key);visit(value);},
                HeapNode::Iterator(it)=>if let Some(source)=&it.source {visit(source);},
                HeapNode::Environment {
                    parent, bindings, ..
                } => {
                    if let Some(parent) = parent {
                        pending.push(*parent);
                    }
                    for value in bindings.values() {
                        if let VmValue::Reference(id) = value {
                            pending.push(*id);
                        }
                    }
                }
                HeapNode::Closure { environment, .. } => pending.push(*environment),
                HeapNode::BoundFunction {target,receiver,args,..} => {visit(target);visit(receiver);for arg in args {visit(arg);}},
                HeapNode::Promise { outcome, .. } => {
                    if let Some(super::promise::Outcome::Fulfilled(value) | super::promise::Outcome::Rejected(value)) = outcome { visit(value); }
                }
                HeapNode::PromiseCapability { promise, .. } => pending.push(*promise),
                HeapNode::PromiseResolver { capability, .. } => pending.push(*capability),
                HeapNode::Native(_) => {}
            }
        }
        let before = self.nodes.len();
        self.nodes.retain(|id, _| live.contains(id));
        self.array_holes.retain(|id, _| live.contains(id));
        self.classes.retain(|id, _| live.contains(id));
        self.array_properties.retain(|id, _| live.contains(id));
        self.frozen.retain(|id| live.contains(id));
        self.dates.retain(|id, _| live.contains(id));
        self.generators.retain(|id, _| live.contains(id));
        self.prototypes.retain(|id,_|live.contains(id));
        self.class_constructors.retain(|id,_|live.contains(id));
        self.readonly_bindings.retain(|id,_|live.contains(id));
        self.method_homes.retain(|id,_|live.contains(id));
        self.class_initializers.retain(|id,_|live.contains(id));
        self.private_elements.retain(|id,_|live.contains(id));
        self.non_enumerable.retain(|id,_|live.contains(id));
        self.builtin_getters.retain(|id,_|live.contains(id));
        self.boxed.retain(|id,_|live.contains(id));
        self.descriptors.retain(|id,_|live.contains(id));
        self.deleted_properties.retain(|id,_|live.contains(id));
        self.non_extensible.retain(|id|live.contains(id));
        let live_nodes = self.nodes.len();
        self.gc_live_nodes = live_nodes;
        self.gc_next_nodes = live_nodes + live_nodes.max(GC_MIN_NODE_GROWTH);
        self.gc_pressure = 0;
        self.gc_pressure_limit = GC_MIN_PRESSURE.max(live_nodes.saturating_mul(GC_PRESSURE_PER_LIVE_NODE));
        let holes_bytes: usize = self
            .array_holes
            .values()
            .map(|s| s.len().saturating_mul(std::mem::size_of::<usize>()))
            .sum();
        self.heap_bytes_estimate = self
            .nodes
            .values()
            .map(|n| node_bytes(n).saturating_add(64))
            .sum::<usize>()
            .saturating_add(holes_bytes);
        if self.heap_bytes_estimate > self.heap_bytes_peak {
            self.heap_bytes_peak = self.heap_bytes_estimate;
        }
        Ok(before - live_nodes)
    }

    pub(super) fn append(&mut self, id: HeapId, items: Vec<VmValue>) -> Result<usize> {
        self.ensure_writable(id)?;
        self.add_pressure(items_bytes(&items))?;
        match self.nodes.get_mut(&id).context("unknown heap reference")? {
            HeapNode::Array(values) => {
                values.extend(items);
                Ok(values.len())
            }
            _ => bail!("result collection requires an array"),
        }
    }

    pub(super) fn set_property(&mut self, id: HeapId, key: String, value: VmValue) -> Result<()> {
        self.add_pressure(value_bytes(&value))?;
        if key == "lastIndex" {
            if let Some(descriptor) = self.regex_descriptor(id) {
                return self.set_property(descriptor, key, value);
            }
        }
        let d=self.descriptor_owner(id,&key)?;
        if let Some((_,d))=d {ensure!(d.accessor.is_none()&&d.writable,"TypeError: Cannot assign to read-only property {key}");}
        let own=self.own_descriptor(id,&key)?.is_some();
        ensure!(own||self.extensible(id),"TypeError: Cannot add property {key}, object is not extensible");
        if matches!(self.get(id)?,HeapNode::Array(_)) {
            if let Ok(index) = key.parse::<usize>() {
                let len = match self.get(id)? {
                    HeapNode::Array(a) => a.len(),
                    _ => 0,
                };
                let length_writable = self
                    .own_descriptor(id, "length")?
                    .map(|d| d.writable)
                    .unwrap_or(true);
                ensure!(
                    index < len || length_writable,
                    "TypeError: Cannot extend a read-only array length"
                );
            }
        }
        if key=="length" && matches!(self.get(id)?,HeapNode::Array(_)) {
            let patch=self.allocate(HeapNode::Object(vec![("value".into(),value)]))?;
            ensure!(self.define_own(id,&key,patch)?,"TypeError: Cannot shrink array past a nonconfigurable property");return Ok(());
        }
        if let Some(keys)=self.deleted_properties.get_mut(&id){keys.remove(&key);}
        self.raw_set_property(id,key,value)
    }
    pub(super) fn raw_set_property(&mut self,id:HeapId,key:String,value:VmValue)->Result<()> {
        let is_func_like = matches!(self.get(id)?,HeapNode::Closure{..}|HeapNode::Native(_)|HeapNode::BoundFunction{..}|HeapNode::PromiseResolver{..}|HeapNode::Promise{..});
        if is_func_like {
            let exists = self.array_properties.get(&id).is_some_and(|p| p.iter().any(|(n, _)| n == &key));
            if !exists {
                self.add_pressure(std::mem::size_of::<(String, VmValue)>().saturating_add(key.len()))?;
            }
            let properties=self.array_properties.entry(id).or_default();
            if let Some((_,old))=properties.iter_mut().find(|(name,_)|*name==key){*old=value;}else{properties.push((key,value));}
            return Ok(());
        }
        let growth_bytes = match self.get(id)? {
            HeapNode::Object(properties) => {
                if properties.iter().any(|(name, _)| name == &key) {
                    0
                } else {
                    std::mem::size_of::<(String, VmValue)>().saturating_add(key.len())
                }
            }
            HeapNode::Array(items) => {
                if key == "length" {
                    if let VmValue::Number(length) = &value {
                        let l = length.get();
                        if l.is_finite() && l >= 0.0 && l.fract() == 0.0 && l <= 1_000_000.0 {
                            let target = l as usize;
                            if target > items.len() {
                                let delta = target - items.len();
                                delta.saturating_mul(std::mem::size_of::<VmValue>().saturating_add(std::mem::size_of::<usize>()))
                            } else { 0 }
                        } else { 0 }
                    } else { 0 }
                } else if let Some(index) = key.parse::<u32>().ok().filter(|n| *n != u32::MAX && n.to_string() == key).map(|n| n as usize) {
                    if index <= 1_000_000 && index >= items.len() {
                        let slot_delta = index + 1 - items.len();
                        let hole_delta = index - items.len();
                        slot_delta
                            .saturating_mul(std::mem::size_of::<VmValue>())
                            .saturating_add(hole_delta.saturating_mul(std::mem::size_of::<usize>()))
                    } else { 0 }
                } else if self.array_properties.get(&id).is_some_and(|p| p.iter().any(|(n, _)| n == &key)) {
                    0
                } else {
                    std::mem::size_of::<(String, VmValue)>().saturating_add(key.len())
                }
            }
            HeapNode::Collection(_) | HeapNode::Iterator(_) => {
                if self.array_properties.get(&id).is_some_and(|p| p.iter().any(|(n, _)| n == &key)) {
                    0
                } else {
                    std::mem::size_of::<(String, VmValue)>().saturating_add(key.len())
                }
            }
            _ => 0,
        };
        if growth_bytes > 0 {
            self.add_pressure(growth_bytes)?;
        }
        match self.nodes.get_mut(&id).context("unknown heap reference")? {
            HeapNode::Object(properties) => {
                if let Some((_, existing)) = properties.iter_mut().find(|(name, _)| name == &key) {
                    *existing = value;
                } else {
                    properties.push((key, value));
                }
                Ok(())
            }
            HeapNode::Array(items) => {
                if key == "length" {
                    let VmValue::Number(length) = value else {
                        bail!("array length must be a number")
                    };
                    let length = length.get();
                    if !length.is_finite()
                        || length < 0.0
                        || length.fract() != 0.0
                        || length > 1_000_000.0
                    {
                        bail!("invalid array length");
                    }
                    let length = length as usize;
                    let holes = self.array_holes.entry(id).or_default();
                    if length > items.len() {
                        holes.extend(items.len()..length);
                        items.resize(length, VmValue::Undefined);
                    } else {
                        items.truncate(length);
                        holes.retain(|index| *index < length);
                    }
                    return Ok(());
                }
                let Some(index) = key.parse::<u32>().ok().filter(|n| *n != u32::MAX && n.to_string() == key).map(|n| n as usize) else {
                    let properties = self.array_properties.entry(id).or_default();
                    if let Some((_, existing)) = properties.iter_mut().find(|(name, _)| *name == key) { *existing = value; }
                    else { properties.push((key, value)); }
                    return Ok(());
                };
                if index > 1_000_000 {
                    bail!("array index exceeds runtime limit");
                }
                let holes = self.array_holes.entry(id).or_default();
                if index >= items.len() {
                    holes.extend(items.len()..index);
                    items.resize(index + 1, VmValue::Undefined);
                }
                holes.remove(&index);
                items[index] = value;
                Ok(())
            }
            HeapNode::Collection(_) | HeapNode::Iterator(_)=>{
                if !self.realm_ready && matches!(self.nodes.get(&id),Some(HeapNode::Collection(c)) if !c.kind.weak()) && key=="size" {
                    bail!("TypeError: Cannot set read-only collection size");
                }
                let properties=self.array_properties.entry(id).or_default();
                if let Some((_,old))=properties.iter_mut().find(|(name,_)|*name==key){*old=value;}else{properties.push((key,value));}
                Ok(())
            }
            _ => bail!("property assignment requires an object"),
        }
    }

    pub(super) fn class_of(&self, id: HeapId) -> Option<&str> {
        self.classes.get(&id).map(String::as_str)
    }

    pub(super) fn new_date(&mut self, ms: f64) -> Result<VmValue> {
        let id = self.allocate(HeapNode::Object(Vec::new()))?;
        self.set_class(id, "Date");
        self.dates.insert(id, JsNumber::new(ms));
        Ok(VmValue::Reference(id))
    }

    pub(super) fn date_value(&self, id: HeapId) -> Option<f64> {
        self.dates.get(&id).map(|n| n.get())
    }

    pub(super) fn freeze(&mut self, id: HeapId) -> Result<()> {
        self.integrity(id, true)
    }

    pub(super) fn ensure_writable(&self, id: HeapId) -> Result<()> {
        if self.frozen.contains(&id) { bail!("TypeError: Cannot modify a frozen object"); }
        Ok(())
    }

    pub(super) fn array_properties(&self, id: HeapId) -> &[(String, VmValue)] {
        self.array_properties.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    pub(super) fn set_class(&mut self, id: HeapId, class: &str) {
        if let Some(proto)=self.intrinsics.get(&format!("{class}.prototype")).copied(){self.prototypes.insert(id,Some(proto));}
        self.classes.insert(id, class.to_owned());
    }

    /// A regular expression value is the object `{"$flow_regex": {pattern, flags}}`.
    fn regex_descriptor(&self, id: HeapId) -> Option<HeapId> {
        let HeapNode::Object(properties) = self.get(id).ok()? else {
            return None;
        };
        let Some((_, VmValue::Reference(descriptor))) = properties.iter().find(|(key, _)| key == "$flow_regex") else {
            return None;
        };
        Some(*descriptor)
    }

    pub(super) fn regex_last_index(&self, id: HeapId) -> VmValue {
        self.regex_descriptor(id)
            .and_then(|descriptor| self.property(descriptor, "lastIndex").ok())
            .filter(|value| !matches!(value, VmValue::Undefined))
            .unwrap_or(VmValue::Number(JsNumber::new(0.0)))
    }

    pub(super) fn regex_parts(&self, id: HeapId) -> Option<(String, String)> {
        let descriptor = self.regex_descriptor(id)?;
        let pattern = self.property(descriptor, "pattern").ok()?;
        let flags = self.property(descriptor, "flags").ok()?;
        match (pattern, flags) {
            (VmValue::String(pattern), VmValue::String(flags)) => Some((pattern, flags)),
            _ => None,
        }
    }

    pub(crate) fn well_known_symbol(&self, name: &str) -> Option<VmValue> {
        self.well_known_symbols.get(name).copied().map(VmValue::Symbol)
    }

    /// Mark an index as a hole after removing or never assigning it.
    pub(super) fn set_hole(&mut self, id: HeapId, index: usize) {
        self.array_holes.entry(id).or_default().insert(index);
    }

    /// Charge and populate holes `[0..len)` for a freshly constructed sparse `new Array(len)`.
    pub(super) fn init_array_holes(&mut self, id: HeapId, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        self.add_pressure(len.saturating_mul(std::mem::size_of::<usize>()))?;
        self.array_holes.entry(id).or_default().extend(0..len);
        Ok(())
    }

    /// Replace an array's elements and holes in one step.
    pub(super) fn replace_array(&mut self, id: HeapId, items: Vec<VmValue>, holes: BTreeSet<usize>) -> Result<()> {
        self.ensure_writable(id)?;
        self.add_pressure(items_bytes(&items))?;
        match self.nodes.get_mut(&id).context("unknown heap reference")? {
            HeapNode::Array(values) => {
                *values = items;
                if holes.is_empty() {
                    self.array_holes.remove(&id);
                } else {
                    self.array_holes.insert(id, holes);
                }
                Ok(())
            }
            _ => bail!("receiver must be an array"),
        }
    }

    pub(super) fn holes(&self, id: HeapId) -> BTreeSet<usize> {
        self.array_holes.get(&id).cloned().unwrap_or_default()
    }

    /// The `delete` operator: an object loses the property, an array index
    /// becomes a hole. Other keys and values are left unchanged.
    pub(super) fn delete_property(&mut self, id: HeapId, key: &str) -> Result<()> {
        ensure!(self.own_descriptor(id,key)?.is_none_or(|d|d.configurable),"TypeError: Cannot delete nonconfigurable property {key}");
        self.raw_delete_property(id,key)?;
        self.descriptors.entry(id).or_default().remove(key);
        // `array_holes` already tracks deleted array indices and every array write keeps
        // it current. A second record here would outlive `push`, `fill` and `sort`, which
        // write elements directly, and hide the new element.
        let array_index = matches!(self.get(id)?, HeapNode::Array(_))
            && key.parse::<usize>().is_ok_and(|index| index.to_string() == key);
        if !array_index {
            self.deleted_properties.entry(id).or_default().insert(key.into());
        }
        if let Some(props)=self.builtin_getters.get_mut(&id){props.remove(key);}
        Ok(())
    }
    pub(super) fn raw_delete_property(&mut self,id:HeapId,key:&str)->Result<()> {
        if let Some(keys)=self.non_enumerable.get_mut(&id){keys.remove(key);}
        match self.nodes.get_mut(&id).context("unknown heap reference")? {
            HeapNode::Object(properties) => properties.retain(|(name, _)| name != key),
            HeapNode::Collection(_) | HeapNode::Iterator(_) | HeapNode::Closure {..} | HeapNode::Native(_) | HeapNode::BoundFunction {..} | HeapNode::PromiseResolver {..}=>if let Some(props)=self.array_properties.get_mut(&id){props.retain(|(name,_)|name!=key);},
            HeapNode::Array(items) => {
                if key == "length" { bail!("TypeError: Cannot delete array length"); }
                if let Some(properties) = self.array_properties.get_mut(&id) { properties.retain(|(name, _)| name != key); }
                if let Ok(index) = key.parse::<usize>() {
                    if index.to_string() == key && index < items.len() {
                        items[index] = VmValue::Undefined;
                        self.array_holes.entry(id).or_default().insert(index);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn has_array_index(&self, id: HeapId, index: usize) -> Result<bool> {
        let HeapNode::Array(items) = self.get(id)? else {
            bail!("receiver must be an array")
        };
        Ok(index < items.len()
            && !self
                .array_holes
                .get(&id)
                .is_some_and(|holes| holes.contains(&index)))
    }

    /// An object's own property, or None when it has no such property.
    pub(super) fn own_property(&self, id: HeapId, key: &str) -> Result<Option<VmValue>> {
        if self.deleted_properties.get(&id).is_some_and(|keys|keys.contains(key)){return Ok(None);}
        if self.descriptors.get(&id).and_then(|m|m.get(key)).is_some_and(|d|d.accessor.is_some()){return Ok(Some(VmValue::Undefined));}
        if key=="lastIndex" && self.regex_parts(id).is_some(){return Ok(Some(self.regex_last_index(id)));}
        if self.builtin_getters.get(&id).is_some_and(|getters|getters.contains_key(key)){return Ok(Some(VmValue::Undefined));}
        if let Some(value)=self.boxed.get(&id).filter(|v|matches!(v,VmValue::String(_)|VmValue::Utf16(_))) {
            let text=super::js_value::string_units(self,value)?;
            if key=="length"{return Ok(Some(VmValue::Number(JsNumber::new(text.len() as f64))));}
            if let Ok(i) = key.parse::<usize>() {
                if i.to_string() == key {
                    if let Some(c) = text.get(i) {
                        return Ok(Some(super::js_value::from_utf16(vec![*c])));
                    }
                }
            }
        }
        if matches!(self.get(id)?,HeapNode::Closure{..}|HeapNode::Native(_)|HeapNode::BoundFunction{..}|HeapNode::PromiseResolver{..}) {
            if let Some((_,value))=self.array_properties(id).iter().find(|(name,_)|name==key){return Ok(Some(value.clone()));}
            return Ok(match (self.get(id)?,key) {
                (HeapNode::BoundFunction{name,..},"name")=>Some(VmValue::String(name.clone())),
                (HeapNode::BoundFunction{length,..},"length")=>Some(VmValue::Number(JsNumber::new(*length as f64))),
                (HeapNode::Closure{function,..}|HeapNode::Native(function),"name")=>Some(VmValue::String(super::js_value::function_name(function).into())),
                (HeapNode::Closure{function,..},"length")=>Some(VmValue::Number(JsNumber::new(self.function_length(function) as f64))),
                (HeapNode::Native(function),"length")=>Some(VmValue::Number(JsNumber::new(super::js_functions::native_length(function) as f64))),
                (HeapNode::PromiseResolver{..},"name")=>Some(VmValue::String(String::new())),
                (HeapNode::PromiseResolver{..},"length")=>Some(VmValue::Number(JsNumber::new(1.0))),
                _=>None,
            });
        }
        Ok(match self.get(id)? {
            HeapNode::Object(properties) => properties
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone()),
            HeapNode::Collection(_) | HeapNode::Iterator(_)=>self.array_properties(id).iter().find(|(name,_)|name==key).map(|(_,value)|value.clone()),
            HeapNode::Array(items) => {
                if key == "length" { Some(VmValue::Number(JsNumber::new(items.len() as f64))) }
                else if let Some(index) = key.parse::<usize>().ok().filter(|n| n.to_string() == key) {
                    if self.has_array_index(id, index)? { Some(items[index].clone()) } else { None }
                } else { self.array_properties(id).iter().find(|(name, _)| name == key).map(|(_, value)| value.clone()) }
            },
            _ => None,
        })
    }

    pub(super) fn property(&self, id: HeapId, key: &str) -> Result<VmValue> {
        match self.get(id)? {
            HeapNode::Object(properties) => Ok(properties
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
                .unwrap_or(VmValue::Undefined)),
            _ => bail!("property lookup requires an object"),
        }
    }

    /// A new environment whose `uninitialized` names stay in their temporal
    /// dead zone until declared.
    pub(super) fn new_environment(
        &mut self,
        parent: Option<HeapId>,
        bindings: BTreeMap<String, VmValue>,
        uninitialized: BTreeSet<String>,
    ) -> Result<HeapId> {
        let mut bindings = bindings;
        for name in &uninitialized {
            bindings.entry(name.clone()).or_insert(VmValue::Undefined);
        }
        self.allocate(HeapNode::Environment {
            parent,
            bindings,
            uninitialized,
        })
    }

    pub(super) fn environment_parent(&self, environment: HeapId) -> Result<Option<HeapId>> {
        match self.get(environment)? {
            HeapNode::Environment { parent, .. } => Ok(*parent),
            _ => bail!("reference is not a lexical environment"),
        }
    }

    /// A fresh copy with the same parent, for the per-iteration bindings of
    /// `for (let …)`: closures made in earlier iterations keep the old copy.
    pub(super) fn copy_environment(&mut self, environment: HeapId) -> Result<HeapId> {
        let node = match self.get(environment)? {
            node @ HeapNode::Environment { .. } => node.clone(),
            _ => bail!("reference is not a lexical environment"),
        };
        self.allocate(node)
    }

    /// Bindings of one environment that have been initialized, without its parents.
    pub(super) fn initialized_bindings(&self, environment: HeapId) -> Result<Vec<(String, VmValue)>> {
        match self.get(environment)? {
            HeapNode::Environment {
                bindings,
                uninitialized,
                ..
            } => Ok(bindings
                .iter()
                .filter(|(name, _)| !uninitialized.contains(*name))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()),
            _ => bail!("reference is not a lexical environment"),
        }
    }

    /// Names declared in one environment, including lexical bindings still
    /// in their temporal dead zone.
    pub(super) fn binding_names(&self, environment: HeapId) -> Result<Vec<String>> {
        match self.get(environment)? {
            HeapNode::Environment { bindings, .. } => Ok(bindings.keys().cloned().collect()),
            _ => bail!("reference is not a lexical environment"),
        }
    }

    /// The environment that binds `name`, innermost first.
    fn binding_owner(&self, mut environment: HeapId, name: &str) -> Result<HeapId> {
        // A cycle can only arise from an invalid or corrupted snapshot.
        let mut visited = BTreeSet::new();
        loop {
            if !visited.insert(environment) {
                bail!("cyclic lexical environment");
            }
            match self.get(environment)? {
                HeapNode::Environment {
                    parent, bindings, ..
                } => {
                    if bindings.contains_key(name) {
                        return Ok(environment);
                    }
                    environment = match parent {
                        Some(parent) => *parent,
                        None => {
                            if let Some(qualified) = crate::host_qualified_hint(name) {
                                bail!("ReferenceError: {name} is not defined (did you mean `{qualified}(...)`?)");
                            }
                            bail!("ReferenceError: {name} is not defined");
                        }
                    };
                }
                _ => bail!("reference is not a lexical environment"),
            }
        }
    }

    fn environment_mut(
        &mut self,
        environment: HeapId,
    ) -> Result<(&mut BTreeMap<String, VmValue>, &mut BTreeSet<String>)> {
        match self
            .nodes
            .get_mut(&environment)
            .context("unknown heap reference")?
        {
            HeapNode::Environment {
                bindings,
                uninitialized,
                ..
            } => Ok((bindings, uninitialized)),
            _ => bail!("reference is not a lexical environment"),
        }
    }

    pub(super) fn lookup_binding(&self, environment: HeapId, name: &str) -> Result<VmValue> {
        let owner = self.binding_owner(environment, name)?;
        let HeapNode::Environment {
            bindings,
            uninitialized,
            ..
        } = self.get(owner)?
        else {
            bail!("reference is not a lexical environment")
        };
        if uninitialized.contains(name) {
            bail!("ReferenceError: Cannot access '{name}' before initialization");
        }
        Ok(bindings.get(name).cloned().unwrap_or(VmValue::Undefined))
    }

    /// Assignment to an existing binding; a let/const in its dead zone throws.
    pub(super) fn assign_binding(
        &mut self,
        environment: HeapId,
        name: &str,
        value: VmValue,
    ) -> Result<()> {
        let owner = self.binding_owner(environment, name)?;
        let (_, uninitialized) = self.environment_mut(owner)?;
        if uninitialized.contains(name) {
            bail!("ReferenceError: Cannot access '{name}' before initialization");
        }
        if self.readonly_bindings.get(&owner).is_some_and(|names|names.contains(name)){bail!("TypeError: Assignment to constant class binding {name}");}
        self.add_pressure(value_bytes(&value))?;
        let (bindings,_)=self.environment_mut(owner)?;
        bindings.insert(name.to_owned(), value);
        Ok(())
    }

    /// The declaration itself: initialize the nearest binding and end its dead zone.
    pub(super) fn initialize_binding(
        &mut self,
        environment: HeapId,
        name: &str,
        value: VmValue,
    ) -> Result<()> {
        self.add_pressure(value_bytes(&value))?;
        let owner = self.binding_owner(environment, name)?;
        let (bindings, uninitialized) = self.environment_mut(owner)?;
        uninitialized.remove(name);
        bindings.insert(name.to_owned(), value);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn previous_object_snapshot_format_remains_readable() {
        let value = json!({"next_id":1,"nodes":{"0":{"Object":{"x":"Null"}}}});
        let heap: Heap = serde_json::from_value(value).unwrap();
        assert_eq!(heap.property(HeapId(0), "x").unwrap(), VmValue::Null);
    }

    #[test]
    fn collection_preserves_reachable_cycles_and_removes_unreachable_nodes() {
        let mut heap = Heap::default();
        let live = heap.allocate(HeapNode::Object(Vec::new())).unwrap();
        let dead = heap.allocate(HeapNode::Object(Vec::new())).unwrap();
        heap.set_property(live, "self".into(), VmValue::Reference(live))
            .unwrap();
        heap.set_property(dead, "self".into(), VmValue::Reference(dead))
            .unwrap();
        assert_eq!(heap.collect(&[VmValue::Reference(live)]).unwrap(), 1);
        assert!(heap.get(live).is_ok());
        assert!(heap.get(dead).is_err());
    }

    #[test]
    fn javascript_numbers_survive_snapshot_without_json_number_loss() {
        let heap = Heap::default();
        for number in [-0.0, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let original = VmValue::Number(JsNumber::new(number));
            let encoded = serde_json::to_vec(&original).unwrap();
            let restored: VmValue = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(original, restored);
            if !number.is_finite() {
                assert!(heap.to_json(&restored).is_err());
            }
        }
    }

    #[test]
    fn failed_import_does_not_leave_partial_heap_nodes() {
        let mut heap = Heap::default();
        let existing = heap.from_json(&json!({"existing": true})).unwrap();
        let initial_count = heap.nodes.len();
        let mut deep = json!(0);
        for _ in 0..130 {
            deep = json!([deep]);
        }
        assert!(heap.from_json(&json!([{}, deep])).is_err());
        assert_eq!(heap.nodes.len(), initial_count);
        assert_eq!(heap.to_json(&existing).unwrap(), json!({"existing": true}));
    }

    #[test]
    fn json_boundary_preserves_shared_references_and_rejects_cycles() {
        let mut heap = Heap::default();
        let shared = heap
            .from_json(&json!({"name":"before", "items":[1,2]}))
            .unwrap();
        let id = match shared {
            VmValue::Reference(id) => id,
            _ => panic!("expected object"),
        };
        let alias = shared.clone();
        heap.set_property(id, "name".into(), VmValue::String("after".into()))
            .unwrap();
        let root = VmValue::Reference(heap.allocate(HeapNode::Array(vec![shared, alias])).unwrap());
        let restored: Heap = serde_json::from_slice(&serde_json::to_vec(&heap).unwrap()).unwrap();
        assert_eq!(
            restored.to_json(&root).unwrap(),
            json!([
                {"name":"after", "items":[1,2]}, {"name":"after", "items":[1,2]}
            ])
        );
        heap.set_property(id, "self".into(), VmValue::Reference(id))
            .unwrap();
        assert!(
            heap.to_json(&root)
                .unwrap_err()
                .to_string()
                .contains("cyclic")
        );
        assert!(heap.to_json(&VmValue::Undefined).is_err());
    }

    #[test]
    fn json_boundary_follows_json_stringify_for_undefined() {
        // As JSON.stringify: omitted from objects, null in arrays.
        let mut heap = Heap::default();
        let object = heap
            .allocate(HeapNode::Object(vec![
                ("kept".into(), VmValue::Null),
                ("dropped".into(), VmValue::Undefined),
            ]))
            .unwrap();
        let array = heap
            .allocate(HeapNode::Array(vec![
                VmValue::Undefined,
                VmValue::Reference(object),
            ]))
            .unwrap();
        assert_eq!(
            heap.to_json(&VmValue::Reference(array)).unwrap(),
            json!([null, {"kept": null}])
        );
    }

    #[test]
    fn shared_object_identity_and_cycles_survive_restore() {
        let mut heap = Heap::default();
        let object = heap.allocate(HeapNode::Object(Vec::new())).unwrap();
        let alias = object;
        heap.set_property(object, "self".into(), VmValue::Reference(object))
            .unwrap();
        heap.set_property(alias, "value".into(), VmValue::String("updated".into()))
            .unwrap();
        let bytes = serde_json::to_vec(&heap).unwrap();
        let restored: Heap = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            restored.property(object, "self").unwrap(),
            VmValue::Reference(object)
        );
        assert_eq!(
            restored.property(object, "value").unwrap(),
            VmValue::String("updated".into())
        );
        assert_eq!(
            restored.property(object, "missing").unwrap(),
            VmValue::Undefined
        );
    }

    #[test]
    fn closures_share_captured_bindings_after_restore() {
        let mut heap = Heap::default();
        let outer = heap
            .new_environment(
                None,
                [("count".into(), VmValue::Number(JsNumber::new(0.0)))].into(),
                BTreeSet::new(),
            )
            .unwrap();
        let inner = heap
            .new_environment(Some(outer), BTreeMap::new(), BTreeSet::new())
            .unwrap();
        let closure = heap
            .allocate(HeapNode::Closure {
                function: "increment".into(),
                environment: inner,
            })
            .unwrap();
        let bytes = serde_json::to_vec(&heap).unwrap();
        let mut restored: Heap = serde_json::from_slice(&bytes).unwrap();
        restored
            .assign_binding(inner, "count", VmValue::Number(JsNumber::new(1.0)))
            .unwrap();
        assert_eq!(
            restored.lookup_binding(outer, "count").unwrap(),
            VmValue::Number(JsNumber::new(1.0))
        );
        assert_eq!(
            restored.get(closure).unwrap(),
            &HeapNode::Closure {
                function: "increment".into(),
                environment: inner
            }
        );
    }

    #[test]
    fn dead_zone_shadowing_and_per_iteration_copies() {
        let mut heap = Heap::default();
        let outer = heap
            .new_environment(None, [("x".into(), VmValue::String("outer".into()))].into(), BTreeSet::new())
            .unwrap();
        // An inner let shadows the outer binding even before it is declared.
        let inner = heap
            .new_environment(Some(outer), BTreeMap::new(), ["x".to_owned()].into())
            .unwrap();
        let error = heap.lookup_binding(inner, "x").unwrap_err().to_string();
        assert!(error.contains("before initialization"), "{error}");
        assert!(heap.assign_binding(inner, "x", VmValue::Null).is_err());
        heap.initialize_binding(inner, "x", VmValue::String("inner".into())).unwrap();
        assert_eq!(heap.lookup_binding(inner, "x").unwrap(), VmValue::String("inner".into()));
        assert_eq!(heap.lookup_binding(outer, "x").unwrap(), VmValue::String("outer".into()));
        let copy = heap.copy_environment(inner).unwrap();
        heap.assign_binding(copy, "x", VmValue::String("next".into())).unwrap();
        assert_eq!(heap.lookup_binding(inner, "x").unwrap(), VmValue::String("inner".into()));
        assert_eq!(heap.environment_parent(copy).unwrap(), Some(outer));
        let missing = heap.lookup_binding(inner, "nothing").unwrap_err().to_string();
        assert!(missing.starts_with("ReferenceError: nothing is not defined"), "{missing}");
    }
}
