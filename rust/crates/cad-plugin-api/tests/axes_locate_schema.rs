use cad_plugin_api::find_command_spec;
use serde_json::json;

#[test]
fn axes_locate_schema_accepts_csv_or_exactly_two_numeric_coordinates() {
    let spec = find_command_spec("cad_axes").expect("registered AEC tool");
    let definition = spec.to_mcp_tool_json();
    let schema = &definition["inputSchema"];
    let locate = &schema["properties"]["locate"];

    assert_eq!(locate["type"], json!(["string", "array"]));
    assert_eq!(locate["items"], json!({ "type": "number" }));
    assert_eq!(locate["minItems"], 2);
    assert_eq!(locate["maxItems"], 2);
    assert_eq!(schema["required"], json!(["file"]));
    assert_eq!(
        spec.args
            .iter()
            .find(|arg| arg.name == "locate")
            .and_then(|arg| arg.cli_flag),
        Some("--locate")
    );
}
