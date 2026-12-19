use cad_plugin_api::command_spec::{generate_mcp_tools_list, McpProfile};
use cad_plugin_api::generate_command_cli_schema_json;
use serde_json::json;

#[test]
fn mcp_bounding_boxes_allow_csv_or_four_numeric_coordinates() {
    let list = generate_mcp_tools_list(McpProfile::Extended);
    let mut keys = Vec::new();
    for tool in list.as_array().expect("tools/list array") {
        let name = tool["name"].as_str().expect("tool name");
        let props = tool["inputSchema"]["properties"]
            .as_object()
            .expect("properties");
        for key in ["bbox", "norm", "like_bbox"] {
            if let Some(schema) = props.get(key) {
                let label = format!("{name}.{key}");
                assert_eq!(schema["type"], json!(["string", "array"]), "{label}");
                assert_eq!(schema["items"], json!({ "type": "number" }), "{label}");
                assert_eq!(schema["minItems"], 4, "{label}");
                assert_eq!(schema["maxItems"], 4, "{label}");
                keys.push((name, key));
            }
        }
        if name == "cad_axes" {
            let locate = &props["locate"];
            assert_eq!(locate["minItems"], 2);
            assert_eq!(locate["maxItems"], 2);
        }
    }
    for key in ["bbox", "norm", "like_bbox"] {
        assert!(
            keys.contains(&("cad_query", key)),
            "{key} is tested on cad_query"
        );
    }

    let cli = generate_command_cli_schema_json("query").expect("CLI command schema");
    for name in ["--bbox", "--norm", "--like-bbox"] {
        let flag = cli["flags"]
            .as_array()
            .expect("flags")
            .iter()
            .find(|flag| flag["name"] == name)
            .expect("published CLI flag");
        assert_eq!(flag["type"], "string");
    }
}
