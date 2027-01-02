//! 内核 getter 自行惰性注册 domain hook（独立测试二进制，只含 1 个测试函数）。
//!
//! 约束：本文件只能有这一个测试函数，且它的首个调用即被测内核入口
//! `protocol::decode_single_tarch_dxf_entity`。同一测试二进制内的测试共享进程与
//! `std::sync::Once`，若再加入别的测试或别的内核调用，它们可能先完成 enabler
//! 注册表挂载，使断言变成恒真。
use _rust_core::protocol::decode_single_tarch_dxf_entity;
use acadrust::entities::unknown_entity::UnknownEntity;
use acadrust::EntityType;

#[test]
fn tarch_decode_registers_enabler_registry_lazily() {
    // 本进程对内核的第一次调用，此前没有任何手动挂载；
    // 若 getter 不自行挂载，enabler 注册表为空，decode 返回 None。
    let mut ent = UnknownEntity::new("TCH_WALL");
    ent.raw_dxf_codes = Some(vec![
        (10, "1000.0".to_string()),
        (20, "2000.0".to_string()),
        (11, "5000.0".to_string()),
        (21, "2000.0".to_string()),
    ]);
    let dec = decode_single_tarch_dxf_entity(&EntityType::Unknown(Box::new(ent)));
    assert!(
        dec.is_some(),
        "内核入口必须自行惰性注册 enabler 注册表（TCH_WALL 经 DXF group codes 可解码）"
    );
}
