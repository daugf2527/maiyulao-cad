//! DWG 写入前对不可编码自定义记录的清理
//! （_rust_core::health_annotate::sanitize_doc_for_dwg_write，进程内 pub API）。
//! 夹具：AC1032 文档 + 4 条 LINE + 无 raw_dwg_data 的 UnknownEntity + 被根字典 MY_KEY 引用的
//! ObjectType::Unknown。断言返回计数与固定格式警告、*Model_Space 与 Dictionary 中的悬挂句柄
//! 被清理且无误删、清理后 DwgWriter 写入成功、读回文档不含自定义记录。
//! 直接调用 pub API 而不经 annotate CLI（已知缺陷：annotate 写入出错时会删除已存在的同名输出文件）；
//! 输出只写 TempDir。

use _rust_core::health_annotate::sanitize_doc_for_dwg_write;
use _rust_core::load_cad_doc;
use acadrust::entities::UnknownEntity;
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, DwgWriter, DxfVersion, EntityType, Handle, Line};

/// 进程内调用直接读取本测试进程的环境变量（如 CADPEEK_NODING_BUDGET_MS、CADPEEK_DOC_CACHE_MB、
/// CADPEEK_TRACE_JSONL、MAIYULAO_CAD_MAX_EXPANDED），它们会改变结果或把文件写到临时目录之外。
/// 测试不修改进程环境，只做只读前置检查。CADPEEK_GIT_HEAD / CADPEEK_SRC_HASH / CADPEEK_BUILD_ID
/// 除外：它们由 build.rs 经 cargo:rustc-env 注入，cargo test 运行测试时也会带入进程环境，生产代码
/// 只在编译期用 env! 读取。
fn assert_no_cadpeek_env() {
    const BUILD_ENV: [&str; 3] = ["CADPEEK_GIT_HEAD", "CADPEEK_SRC_HASH", "CADPEEK_BUILD_ID"];
    let set: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_"))
        .filter(|k| !BUILD_ENV.contains(&k.as_str()))
        .collect();
    assert!(
        set.is_empty(),
        "进程内测试要求环境中没有 CADPEEK_*/MAIYULAO_* 变量，请在未设置这些变量的环境中运行：{set:?}"
    );
}

const CUSTOM_ENTITY: &str = "MY_CUSTOM_ENTITY";
const CUSTOM_OBJECT: &str = "MY_CUSTOM_OBJECT";
const DICT_KEY: &str = "MY_KEY";

struct Fixture {
    doc: CadDocument,
    lines: Vec<Handle>,
    custom_entity: Handle,
    custom_object: Handle,
}

fn doc_with_lines() -> (CadDocument, Vec<Handle>) {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let lines: Vec<Handle> = [
        (0.0, 0.0, 100.0, 0.0),
        (100.0, 0.0, 100.0, 50.0),
        (100.0, 50.0, 0.0, 50.0),
        (0.0, 50.0, 0.0, 0.0),
    ]
    .into_iter()
    .map(|(x0, y0, x1, y1)| {
        doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
            .expect("add line")
    })
    .collect();
    (doc, lines)
}

/// *Model_Space 中无 raw_dwg_data 的 UnknownEntity + 无 raw_dwg_data、被根字典以 DICT_KEY
/// 引用的 ObjectType::Unknown。
/// ObjectType::Unknown 用全字段字面量构造：该枚举变体没有构造器（枚举变体也不能用 `..Default::default()`），
/// 字面量与 Cargo.lock 锁定的 acadrust 修订绑定；acadrust 提供构造器后改用构造器。
fn fixture_with_unencodable_records() -> Fixture {
    let (mut doc, lines) = doc_with_lines();
    let custom_entity = doc
        .add_entity(EntityType::Unknown(Box::new(UnknownEntity::new(CUSTOM_ENTITY))))
        .expect("add custom entity");
    let root = doc.header.named_objects_dict_handle;
    let custom_object = doc.allocate_handle();
    doc.objects.insert(
        custom_object,
        ObjectType::Unknown {
            type_name: CUSTOM_OBJECT.to_string(),
            handle: custom_object,
            owner: root,
            raw_dxf_codes: None,
            raw_dwg_data: None,
            raw_dwg_handle_bits: 0,
            raw_dwg_version: None,
        },
    );
    match doc.objects.get_mut(&root) {
        Some(ObjectType::Dictionary(dict)) => dict.add_entry(DICT_KEY, custom_object),
        _ => panic!("CadDocument::new() must create the named-object dictionary"),
    }
    Fixture {
        doc,
        lines,
        custom_entity,
        custom_object,
    }
}

/// 全部 Dictionary.entries 指向的句柄。
fn dictionary_targets(doc: &CadDocument) -> Vec<Handle> {
    doc.objects
        .values()
        .filter_map(|obj| match obj {
            ObjectType::Dictionary(dict) => Some(dict.entries.iter().map(|(_, h)| *h)),
            _ => None,
        })
        .flatten()
        .collect()
}

fn root_dictionary_has(doc: &CadDocument, key: &str) -> bool {
    matches!(
        doc.objects.get(&doc.header.named_objects_dict_handle),
        Some(ObjectType::Dictionary(dict)) if dict.contains_key(key)
    )
}

#[test]
fn sanitize_drops_unencodable_records_and_dangling_handles() {
    assert_no_cadpeek_env();
    let Fixture {
        mut doc,
        lines,
        custom_entity,
        custom_object,
    } = fixture_with_unencodable_records();
    // 前置：自定义记录确实挂在 *Model_Space 与字典上，且不清理就无法写 DWG。
    let ms = doc.block_records.get("*Model_Space").expect("model space");
    assert!(ms.entity_handles.contains(&custom_entity));
    assert!(dictionary_targets(&doc).contains(&custom_object));
    match DwgWriter::write_to_vec(&doc) {
        Ok(bytes) => panic!(
            "unsanitized document must be rejected, got {} bytes",
            bytes.len()
        ),
        // 按错误变体匹配，不依赖 acadrust 的错误措辞。
        Err(err) => assert!(matches!(err, acadrust::DxfError::NotImplemented(_)), "{err}"),
    }
    let objects_before = doc.objects.len();

    let (omitted, warnings) = sanitize_doc_for_dwg_write(&mut doc);

    assert_eq!(omitted, 2);
    assert_eq!(
        warnings,
        vec![
            format!(
                "Omitted non-encodable custom entity {CUSTOM_ENTITY} (handle {:X}) for DWG AC1032",
                custom_entity.value()
            ),
            format!(
                "Omitted non-encodable custom object {CUSTOM_OBJECT} (handle {:X}) for DWG AC1032",
                custom_object.value()
            ),
        ]
    );
    // 实体：从文档与全部块记录中移除（acadrust remove_entity 故意保留块记录句柄，只能由 sanitize 清理）。
    assert!(doc.get_entity(custom_entity).is_none());
    assert_eq!(
        doc.block_records
            .get("*Model_Space")
            .expect("model space")
            .entity_handles,
        lines
    );
    assert!(doc
        .block_records
        .iter()
        .all(|br| !br.entity_handles.contains(&custom_entity)));
    // 对象：只删除自定义对象本身，字典悬挂引用被清理，其余根字典条目保留。
    assert!(!doc.objects.contains_key(&custom_object));
    assert_eq!(doc.objects.len(), objects_before - 1);
    assert!(!dictionary_targets(&doc).contains(&custom_object));
    assert!(!root_dictionary_has(&doc, DICT_KEY));
    assert!(root_dictionary_has(&doc, "ACAD_LAYOUT"));

    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("sanitized.dwg");
    DwgWriter::write_to_file(&out, &doc).expect("DWG write after sanitize");
    assert!(std::fs::metadata(&out).expect("written DWG").len() > 0);
}

#[test]
fn clean_document_is_left_untouched() {
    assert_no_cadpeek_env();
    let (mut doc, lines) = doc_with_lines();
    let objects_before = doc.objects.len();
    // 基线：默认文档对象与普通实体不被误判，证明上一测试中的 2 只来自注入的记录。
    assert_eq!(sanitize_doc_for_dwg_write(&mut doc), (0, Vec::<String>::new()));
    assert_eq!(doc.entities().count(), lines.len());
    assert_eq!(doc.objects.len(), objects_before);
    // 夹具本身可写：清理后写入失败可归因于 sanitize 而不是夹具。
    if let Err(err) = DwgWriter::write_to_vec(&doc) {
        panic!("clean document must be writable: {err}");
    }
}

#[test]
fn sanitized_dwg_reloads_without_custom_records() {
    assert_no_cadpeek_env();
    let Fixture { mut doc, lines, .. } = fixture_with_unencodable_records();
    assert_eq!(sanitize_doc_for_dwg_write(&mut doc).0, 2);
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("roundtrip.dwg");
    DwgWriter::write_to_file(&out, &doc).expect("DWG write after sanitize");

    let (back, _probe) = load_cad_doc(&out).expect("reload sanitized DWG");
    assert_eq!(
        back.model_space_entities()
            .filter(|e| matches!(e, EntityType::Line(_)))
            .count(),
        lines.len()
    );
    assert!(!back.entities().any(|e| matches!(e, EntityType::Unknown(_))));
    assert!(!back.objects.values().any(
        |o| matches!(o, ObjectType::Unknown { type_name, .. } if type_name.as_str() == CUSTOM_OBJECT)
    ));
    assert!(!root_dictionary_has(&back, DICT_KEY));
    assert!(root_dictionary_has(&back, "ACAD_LAYOUT"));
}
