//! 内核 enabler 注册表惰性初始化（独立测试二进制，只含 1 个测试函数）。
//!
//! 约束：本文件只能有这一个测试函数，且它的首个内核调用即被测入口
//! `protocol::decode_single_tarch_dxf_entity`。同一测试二进制内的测试共享进程与 `std::sync::OnceLock`，
//! 若再加入别的测试或别的内核调用，它们可能先完成注册表初始化，使首个断言变成恒真。
use _rust_core::protocol::decode_single_tarch_dxf_entity;
use acadrust::entities::UnknownEntity;
use acadrust::EntityType;

#[test]
fn enabler_registry_initializes_lazily() {
    // 本进程对内核的第一次调用，此前没有任何手动注册；
    // 若入口不自行初始化注册表，enabler 槽位为空，解码返回 None。
    let mut twall = UnknownEntity::new("TCH_WALL");
    twall.raw_dxf_codes = Some(vec![
        (10, "0.0".into()),
        (20, "0.0".into()),
        (11, "1000.0".into()),
        (21, "0.0".into()),
        (40, "200.0".into()),
    ]);
    let decoded = decode_single_tarch_dxf_entity(&EntityType::Unknown(twall));
    assert!(
        decoded.is_some(),
        "内核入口必须自行惰性初始化 enabler 注册表"
    );
}
