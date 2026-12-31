//! Accept the names that reads return (`start`/`end`, `text`) for `from`/`to` and `value` (#243).
//!
//! Snapping, dimension chains and the default dimension height read the raw JSON before serde sees it, so
//! aliases are renamed on the raw object instead of being declared on `Shape`.
use super::schema::Item;
use serde::{de::Error, Deserialize, Deserializer};
use serde_json::Value;

/// (accepted alias, canonical field)
type Alias = (&'static str, &'static str);

const START: Alias = ("start", "from");
const END: Alias = ("end", "to");
const TEXT: Alias = ("text", "value");

/// Rename the aliases of one entity, `add` or `set` object in place. Other operations keep their fields:
/// `extend` uses `end` for the side to extend. An alias given next to its canonical field stays, so that
/// typing the object refuses it as an unknown field. Non-objects are left for the caller to report.
pub(super) fn normalize(item: &mut Value) {
    let Some(obj) = item.as_object_mut() else {
        return;
    };
    let name = |key: &str| obj.get(key).and_then(Value::as_str);
    let aliases: &[Alias] = match (name("op"), name("type")) {
        (Some("set"), _) => &[START, END, TEXT],
        (None | Some("add"), Some("line" | "rect" | "dimension")) => &[START, END],
        (None | Some("add"), Some("text" | "mtext" | "multileader")) => &[TEXT],
        _ => return,
    };
    for &(alias, field) in aliases {
        if obj.contains_key(field) {
            continue;
        }
        if let Some(value) = obj.remove(alias) {
            obj.insert(field.to_owned(), value);
        }
    }
}

/// Deserialize block entities, which are typed without passing through `Batch::add`.
pub(super) fn items<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Item>, D::Error> {
    Vec::<Value>::deserialize(deserializer)?
        .into_iter()
        .map(|mut raw| {
            normalize(&mut raw);
            serde_json::from_value(raw).map_err(D::Error::custom)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn normalized(mut item: Value) -> Value {
        normalize(&mut item);
        item
    }

    #[test]
    fn renames_aliases_by_entity_type() {
        for kind in ["line", "rect", "dimension"] {
            assert_eq!(
                normalized(json!({"type": kind, "start": [0, 1], "end": {"snap": "end", "of": "a"}})),
                json!({"type": kind, "from": [0, 1], "to": {"snap": "end", "of": "a"}})
            );
        }
        for kind in ["text", "mtext", "multileader"] {
            assert_eq!(
                normalized(json!({"type": kind, "text": "A"})),
                json!({"type": kind, "value": "A"})
            );
        }
        assert_eq!(
            normalized(json!({"op": "set", "handle_hex": "1F", "start": [0, 0], "end": [1, 0], "text": "A"})),
            json!({"op": "set", "handle_hex": "1F", "from": [0, 0], "to": [1, 0], "value": "A"})
        );
    }

    #[test]
    fn leaves_other_objects_alone() {
        for item in [
            json!({"type": "line", "from": [0, 0], "to": [1, 0]}),
            json!({"type": "line", "from": [0, 0], "start": [5, 5], "to": [1, 0]}),
            json!({"type": "dimension", "text": "A"}),
            json!({"type": "circle", "start": [0, 0]}),
            json!({"op": "extend", "handle_hex": "1F", "to": "2A", "end": "start"}),
            json!([1, 2]),
        ] {
            assert_eq!(normalized(item.clone()), item);
        }
    }
}
