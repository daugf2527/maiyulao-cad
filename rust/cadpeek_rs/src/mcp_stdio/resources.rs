//! MCP resource templates: fixed `maiyulao-cad://` aliases of read-only tool calls.
//!
//! A template URI only carries the path arguments of one call; every other argument is
//! fixed, so `resources/read` answers with the same JSON text as the equivalent
//! `tools/call`. Templates only map tools that write no files and return no image bytes
//! (inspect, query, measure, audit, diff); render and annotate have no resource form.
use serde_json::{json, Value};
use std::path::Path;

/// Media type of every template and of every resource text.
pub(super) const MIME_TYPE: &str = "application/json";

pub(super) struct Template {
    pub(super) uri_template: &'static str,
    pub(super) name: &'static str,
    pub(super) description: &'static str,
    pub(super) tool: &'static str,
}

const TEMPLATES: [Template; 6] = [
    Template {
        uri_template: "maiyulao-cad://inspect/{+file}",
        name: "inspect",
        description: "Same JSON text as tools/call cad_inspect with {file}. file is the absolute path of one drawing or .dst file; directories are rejected. Percent-encode characters outside the URI reserved and unreserved sets. Every %XX is decoded, so send a literal % as %25.",
        tool: "cad_inspect",
    },
    Template {
        uri_template: "maiyulao-cad://query/texts/{offset}/{+file}",
        name: "query-texts",
        description: "Same JSON text as tools/call cad_query with {file, types: ANY_TEXT, offset}: one page of text entities from a decimal offset. file is an absolute path. Percent-encode characters outside the URI reserved and unreserved sets. Every %XX is decoded, so send a literal % as %25.",
        tool: "cad_query",
    },
    Template {
        uri_template: "maiyulao-cad://measure/{+file}",
        name: "measure",
        description: "Same JSON text as tools/call cad_measure with {file}. file is an absolute path. Percent-encode characters outside the URI reserved and unreserved sets. Every %XX is decoded, so send a literal % as %25.",
        tool: "cad_measure",
    },
    Template {
        uri_template: "maiyulao-cad://audit/{+file}",
        name: "audit",
        description: "Same JSON text as tools/call cad_audit with {file} for one drawing. file is an absolute path; directories and .dst files use audit-project. Percent-encode characters outside the URI reserved and unreserved sets. Every %XX is decoded, so send a literal % as %25.",
        tool: "cad_audit",
    },
    Template {
        uri_template: "maiyulao-cad://audit/project/{+path}",
        name: "audit-project",
        description: "Same JSON text as tools/call cad_audit with {file: path} for a directory or .dst file. path is absolute. Percent-encode characters outside the URI reserved and unreserved sets. Every %XX is decoded, so send a literal % as %25.",
        tool: "cad_audit",
    },
    Template {
        uri_template: "maiyulao-cad://diff/{file_a}/{+file_b}",
        name: "diff",
        description: "Same JSON text as tools/call cad_diff with {file_a, file_b}; no redline output is written. Both paths are absolute. file_a is one URI segment: percent-encode every character outside the unreserved set, slashes as %2F. Percent-encode characters of file_b outside the URI reserved and unreserved sets. Every %XX is decoded, so send a literal % as %25.",
        tool: "cad_diff",
    },
];

/// The `resources/templates/list` result.
pub(super) fn templates_list() -> Value {
    let templates: Vec<Value> = TEMPLATES
        .iter()
        .map(|t| {
            json!({
                "uriTemplate": t.uri_template,
                "name": t.name,
                "description": t.description,
                "mimeType": MIME_TYPE,
            })
        })
        .collect();
    json!({ "resourceTemplates": templates })
}

/// The literal part of a template before its first variable.
fn prefix(template: &Template) -> &'static str {
    template
        .uri_template
        .split_once('{')
        .map_or(template.uri_template, |(literal, _)| literal)
}

/// Decodes every `%XX` (two hex digits) into its byte and keeps all other bytes; the
/// result must be UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let mut bytes = s.bytes();
    let mut out = Vec::with_capacity(s.len());
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            out.push((high * 16 + low) as u8);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// A percent-decoded path variable; only absolute paths are accepted.
fn absolute(raw: &str) -> Option<String> {
    percent_decode(raw).filter(|path| Path::new(path).is_absolute())
}

/// The template a URI matches and the arguments of its tool call. Pure: the path is not
/// looked at on disk, see [`target_allowed`].
pub(super) fn parse_uri(uri: &str) -> Option<(&'static Template, Value)> {
    // The longest literal prefix wins, so audit/project/ is matched before audit/.
    let template = TEMPLATES
        .iter()
        .filter(|t| uri.starts_with(prefix(t)))
        .max_by_key(|t| prefix(t).len())?;
    let rest = &uri[prefix(template).len()..];
    let args = match template.name {
        "query-texts" => {
            let (offset, file) = rest.split_once('/')?;
            if !offset.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let offset: u64 = offset.parse().ok()?;
            json!({"file": absolute(file)?, "types": "ANY_TEXT", "offset": offset})
        }
        "diff" => {
            let (file_a, file_b) = rest.split_once('/')?;
            json!({"file_a": absolute(file_a)?, "file_b": absolute(file_b)?})
        }
        _ => json!({"file": absolute(rest)?}),
    };
    Some((template, args))
}

/// Whether the path names a target the template may read; checked on disk by the worker
/// right before the call. A directory inspect writes a catalog, and directories and `.dst`
/// files are project audits, which only the audit-project template reads.
pub(super) fn target_allowed(template: &Template, args: &Value) -> bool {
    // The tools trim the path argument, so check the path they will open.
    let file = args.get("file").and_then(Value::as_str).unwrap_or_default();
    let path = Path::new(file.trim());
    let project = || path.is_dir() || crate::project_audit::is_dst_path(path);
    match template.name {
        "inspect" => !path.is_dir(),
        "audit" => !project(),
        "audit-project" => project(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a `{+var}` expansion keeps besides the unreserved characters.
    const RESERVED: &[u8] = b":/?#[]@!$&'()*+,;=";

    /// Percent-encodes every byte outside the unreserved set and `keep`.
    fn encode(s: &str, keep: &[u8]) -> String {
        s.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || keep.contains(&b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect()
    }

    /// The template name and the serialized arguments, which pins their key order.
    fn parsed(uri: &str) -> (&'static str, String) {
        let (template, args) = parse_uri(uri).unwrap_or_else(|| panic!("{uri} does not parse"));
        (template.name, args.to_string())
    }

    #[test]
    fn parses_each_template() {
        let path = std::env::temp_dir().join("a.dwg");
        let file = path.to_str().expect("UTF-8 temp path");
        let plus = encode(file, RESERVED);
        let cases = [
            (format!("maiyulao-cad://inspect/{plus}"), "inspect", json!({"file": file})),
            (
                format!("maiyulao-cad://query/texts/5/{plus}"),
                "query-texts",
                json!({"file": file, "types": "ANY_TEXT", "offset": 5}),
            ),
            (format!("maiyulao-cad://measure/{plus}"), "measure", json!({"file": file})),
            (format!("maiyulao-cad://audit/{plus}"), "audit", json!({"file": file})),
            (format!("maiyulao-cad://audit/project/{plus}"), "audit-project", json!({"file": file})),
            (
                format!("maiyulao-cad://diff/{}/{plus}", encode(file, b"")),
                "diff",
                json!({"file_a": file, "file_b": file}),
            ),
        ];
        for (uri, name, args) in &cases {
            assert_eq!(parsed(uri), (*name, args.to_string()), "{uri}");
        }
        let names: Vec<&str> = TEMPLATES.iter().map(|t| t.name).collect();
        assert_eq!(names, cases.map(|(_, name, _)| name), "one case per template, in list order");
    }

    #[test]
    fn diff_decodes_first_segment() {
        let (name, args) = parsed("maiyulao-cad://diff/%2Ftmp%2Fa.dwg//tmp/b.dwg");
        assert_eq!(name, "diff");
        assert_eq!(args, json!({"file_a": "/tmp/a.dwg", "file_b": "/tmp/b.dwg"}).to_string());
    }

    #[test]
    fn query_offset_is_u64() {
        for offset in ["abc", "-1", "+1", "", "1.5", "18446744073709551616"] {
            let uri = format!("maiyulao-cad://query/texts/{offset}//tmp/a.dwg");
            assert!(parse_uri(&uri).is_none(), "{uri}");
        }
        let (template, args) = parse_uri("maiyulao-cad://query/texts/18446744073709551615//tmp/a.dwg")
            .expect("the largest u64 offset parses");
        assert_eq!(template.name, "query-texts");
        assert_eq!(args.get("offset"), Some(&json!(u64::MAX)));
    }

    #[test]
    fn relative_paths_are_rejected() {
        for uri in [
            "maiyulao-cad://inspect/a.dwg",
            "maiyulao-cad://inspect/",
            "maiyulao-cad://measure/./a.dwg",
            "maiyulao-cad://audit/a.dwg",
            "maiyulao-cad://audit/project/p",
            "maiyulao-cad://query/texts/0/a.dwg",
            "maiyulao-cad://diff/a.dwg//tmp/b.dwg",
            "maiyulao-cad://diff/%2Ftmp%2Fa.dwg/b.dwg",
        ] {
            assert!(parse_uri(uri).is_none(), "{uri}");
        }
    }

    #[test]
    fn bad_percent_escapes_are_rejected() {
        assert_eq!(percent_decode("%G1"), None);
        assert_eq!(percent_decode("a%2"), None);
        assert_eq!(percent_decode("%FF"), None);
        assert_eq!(percent_decode("%c3%A9%25"), Some("\u{e9}%".to_owned()));
        for uri in [
            "maiyulao-cad://inspect//tmp/%G1.dwg",
            "maiyulao-cad://inspect//tmp/a.dwg%2",
            "maiyulao-cad://inspect//tmp/%FF.dwg",
            "maiyulao-cad://diff/%2Ftmp%2F%G1.dwg//tmp/b.dwg",
        ] {
            assert!(parse_uri(uri).is_none(), "{uri}");
        }
    }

    #[test]
    fn unknown_prefix_and_scheme_are_rejected() {
        for uri in [
            "file:///a.dwg",
            "maiyulao-cad:/inspect//tmp/a.dwg",
            "maiyulao-cad://inspect",
            "maiyulao-cad://render//tmp/a.dwg",
            "maiyulao-cad://annotate//tmp/a.dwg",
            "maiyulao-cad://query/entities/0//tmp/a.dwg",
        ] {
            assert!(parse_uri(uri).is_none(), "{uri}");
        }
    }

    #[test]
    fn project_prefix_wins() {
        let (template, args) =
            parse_uri("maiyulao-cad://audit/project//tmp/p").expect("project audit parses");
        assert_eq!(template.name, "audit-project");
        assert_eq!(template.tool, "cad_audit");
        assert_eq!(args, json!({"file": "/tmp/p"}));
    }

    #[test]
    fn templates_have_no_write_tools() {
        let names: Vec<&str> = TEMPLATES.iter().map(|t| t.name).collect();
        assert_eq!(names, ["inspect", "query-texts", "measure", "audit", "audit-project", "diff"]);
        for t in &TEMPLATES {
            assert!(!["cad_render", "cad_annotate"].contains(&t.tool), "{}", t.name);
            for word in ["render", "annotate", "doctor", "schema"] {
                assert!(!t.uri_template.contains(word), "{}", t.uri_template);
            }
        }
    }

    #[test]
    fn templates_say_how_to_send_a_literal_percent() {
        // Every %XX in a path is decoded, so each description ends by saying how to send a %.
        for t in &TEMPLATES {
            assert!(
                t.description.ends_with("Every %XX is decoded, so send a literal % as %25."),
                "{}",
                t.name
            );
        }
        let list = templates_list();
        let listed = list
            .get("resourceTemplates")
            .and_then(Value::as_array)
            .expect("resourceTemplates is an array");
        assert_eq!(listed.len(), 6);
        for t in listed {
            let description = t.get("description").and_then(Value::as_str).expect("a description");
            assert!(description.contains("%25"), "{description}");
        }
    }

    #[test]
    fn literal_percent_is_sent_as_25() {
        // Paths are decoded exactly once: a%41.dwg goes out as a%2541.dwg and comes back as
        // a%41.dwg, while a bare %41 is the letter A.
        let dir = std::env::temp_dir();
        let literal = dir.join("a%41.dwg");
        let literal = literal.to_str().expect("UTF-8 temp path");
        let letter = dir.join("aA.dwg");
        let letter = letter.to_str().expect("UTF-8 temp path");
        let (plus, simple) = (encode(literal, RESERVED), encode(literal, b""));
        let bare = |sent: &str| {
            let head = sent.strip_suffix("a%2541.dwg").expect("the literal % is sent as %25");
            format!("{head}a%41.dwg")
        };
        let cases = [
            (format!("maiyulao-cad://inspect/{plus}"), json!({"file": literal})),
            (format!("maiyulao-cad://inspect/{}", bare(&plus)), json!({"file": letter})),
            (
                format!("maiyulao-cad://query/texts/0/{plus}"),
                json!({"file": literal, "types": "ANY_TEXT", "offset": 0}),
            ),
            (
                format!("maiyulao-cad://diff/{simple}/{plus}"),
                json!({"file_a": literal, "file_b": literal}),
            ),
            (
                format!("maiyulao-cad://diff/{}/{}", bare(&simple), bare(&plus)),
                json!({"file_a": letter, "file_b": letter}),
            ),
        ];
        for (uri, args) in &cases {
            assert_eq!(parsed(uri).1, args.to_string(), "{uri}");
        }
    }
}
