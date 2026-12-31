use super::STDERR_TAIL_BYTES;
use super::support::path_str;
use serde_json::Value;
use std::path::Path;

/// 读取 stderr 捕获文件的末尾约 STDERR_TAIL_BYTES 字节，临时目录绝对路径替换为 <tmp>
pub(super) fn stderr_tail(path: &Path, tmp: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let start = bytes.len().saturating_sub(STDERR_TAIL_BYTES);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    text.replace(&quoted[1..quoted.len() - 1], "<tmp>")
        .replace(path_str(tmp), "<tmp>")
}

/// 组码与值各占一行的 DXF 片段
pub(super) fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// R12 图纸：$ACADVER AC1009、$INSUNITS 4（毫米），ENTITIES 中一条从 (0,0) 到 (len,len) 的 LINE
pub(super) fn write_line_dxf(path: &Path, len: &str) {
    let body = [
        dxf(&[
            "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70",
            "4", "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0",
            "11", len, "21", len, "31", "0", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat();
    std::fs::write(path, body).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// 根对象 degraded_reasons（缺省视为空）
pub(super) fn reasons(v: &Value) -> Vec<&str> {
    v["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().map(|r| r.as_str().expect("reason is a string")).collect())
        .unwrap_or_default()
}
