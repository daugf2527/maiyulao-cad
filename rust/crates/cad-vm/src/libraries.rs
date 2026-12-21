//! Host module registry mapping module names to exported method targets.
use super::BTreeMap;

pub type Libraries = BTreeMap<String, BTreeMap<String, String>>;

pub fn identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '$'))
        && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
}

pub fn reserved(name: &str) -> bool {
    matches!(
        name,
        "await"
            | "yield"
            | "delete"
            | "void"
            | "typeof"
            | "instanceof"
            | "in"
            | "super"
            | "with"
            | "debugger"
            | "extends"
            | "enum"
            | "implements"
            | "interface"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "static"
            | "default"
            | "case"
            | "JSON"
            | "Promise"
            | "function"
            | "var"
            | "let"
            | "const"
            | "if"
            | "else"
            | "while"
            | "for"
            | "do"
            | "return"
            | "throw"
            | "try"
            | "catch"
            | "finally"
            | "class"
            | "new"
            | "this"
            | "true"
            | "false"
            | "null"
            | "switch"
            | "break"
            | "continue"
            | "import"
            | "export"
    ) || name.starts_with("$temp")
}

/// Default empty module catalog; host bindings are supplied per execution via `CadVmHost`.
pub fn builtin() -> Libraries {
    Libraries::new()
}
