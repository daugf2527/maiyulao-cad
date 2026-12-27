#![cfg(all(feature = "cli", feature = "agent-compiler"))]
use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{DwgReader, EntityType, Handle};

#[test]
fn existing_file_trim_extend_and_offset_accept_hex_handles_via_ref() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let src = dir.path().join("src.dwg");
    _rust_core::drawing::create(
        &serde_json::json!({
            "units": "mm",
            "entities": [
                {"type":"line","layer":"0","from":[0,10],"to":[100,10]},
                {"type":"line","layer":"0","from":[50,0],"to":[50,40]},
                {"type":"line","layer":"0","from":[0,30],"to":[30,30]}
            ]
        }),
        src.to_str().unwrap(),
    )
    .expect("create fixture");

    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let mut hs: Vec<Handle> = doc0.entities().map(|e| e.common().handle).collect();
    hs.sort_unstable();
    let [h_trim, h_wall, h_ext] = hs[..] else {
        panic!("expected 3 lines, got {}", hs.len());
    };

    let code = format!(
        r#"
        const doc = cad.open("src.dwg");
        const tx = doc.beginEdit();
        tx.trim({h_trim:?}, {h_wall:?}, [80, 10]);
        tx.extend({h_ext:?}, {h_wall:?}, {{ end: "end" }});
        tx.offset({h_ext:?}, 5, "left");
        return tx.commit("out.dwg");
        "#,
        h_trim = format!("{:X}", h_trim.value()),
        h_wall = format!("{:X}", h_wall.value()),
        h_ext = format!("{:X}", h_ext.value()),
    );
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_path_buf()),
        max_instructions: 5_000_000,
        filename: "edit.js".to_owned(),
        ..Default::default()
    };
    let res = eval_cad_script(&code, &opts).expect("trim/extend/offset on existing handles must succeed");
    assert_eq!(res["ok"], true, "{res}");

    let saved = DwgReader::from_file(dir.path().join("out.dwg")).unwrap().read().unwrap();
    let EntityType::Line(trimmed) = saved.get_entity(h_trim).unwrap() else { panic!() };
    let EntityType::Line(extended) = saved.get_entity(h_ext).unwrap() else { panic!() };
    assert!((trimmed.end.x - 50.0).abs() < 1e-6, "{trimmed:?}");
    assert!((extended.end.x - 50.0).abs() < 1e-6, "{extended:?}");
}
