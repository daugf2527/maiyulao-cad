//! Fixed input only. No eval, filesystem or drawing-session API is exported.
#![cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]

use anyhow::{ensure, Result};
use cad_vm::{CadVm, CadVmConfig, CadVmHost, HostReturn, NoopHost};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod browser;

struct ProbeHost;

impl CadVmHost for ProbeHost {
    fn modules(&self) -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([(
            "__cad_native".into(),
            vec!["sourceLine".into(), "traceEnabled".into()],
        )])
    }

    fn call_module(
        &mut self,
        module: &str,
        method: &str,
        _: Vec<Value>,
    ) -> Result<HostReturn, String> {
        match (module, method) {
            ("__cad_native", "sourceLine") => Ok(HostReturn::Json(Value::Null)),
            ("__cad_native", "traceEnabled") => Ok(HostReturn::Json(Value::Bool(false))),
            _ => Err(format!("unsupported probe call: {module}.{method}")),
        }
    }
}

// Do not silently drop unsupported entities or attributes in this narrow adapter.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Shape {
    Line { from: [f64; 2], to: [f64; 2] },
    Circle { center: [f64; 2], radius: f64 },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    units: String,
    layers: Vec<Value>,
    entities: Vec<Shape>,
}

fn plan() -> Result<Vec<Shape>> {
    let result = CadVm::default().eval_with_module_bootstrap(
        "cad",
        include_str!("../../../../cadpeek_rs/src/compiler_host/cad_stdlib.js"),
        include_str!("plan.ts"),
        &mut ProbeHost,
    )?;
    let plan: Plan = serde_json::from_value(result.value)?;
    ensure!(
        plan.units == "mm" && plan.layers.is_empty(),
        "unexpected plan metadata"
    );
    ensure!(plan.entities.len() == 11, "incomplete plan");
    Ok(plan.entities)
}

fn check_vm() -> Result<()> {
    let vm = CadVm::new(CadVmConfig {
        max_instructions: 3000,
        ..CadVmConfig::default()
    });
    let answer = vm.eval("const x: number = 3; x + 4", &mut NoopHost)?;
    ensure!(answer.value == 7, "unexpected TypeScript result");
    for (source, expected) in [
        ("require('fs')", "PREFLIGHT_ERROR"),
        ("const broken = (;", "SYNTAX_ERROR"),
        (
            "let n = 0; while (n < 100000) n++;",
            "INSTRUCTION_BUDGET_EXCEEDED",
        ),
    ] {
        let result = vm.eval(source, &mut NoopHost);
        ensure!(
            matches!(&result, Err(e) if e.code == expected),
            "expected {expected}, got {result:?}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_and_limits_work_before_and_after_bootstrap() -> Result<()> {
        check_vm()?;
        let entities = plan()?;
        assert_eq!(
            entities[0],
            Shape::Line {
                from: [0., 0.],
                to: [3800., 0.]
            }
        );
        assert_eq!(
            entities[10],
            Shape::Circle {
                center: [7800., 4500.],
                radius: 180.
            }
        );
        assert_eq!(plan()?, entities);
        check_vm()
    }

    #[test]
    fn out_of_scope_drawing_data_is_rejected() {
        for s in [
            r#"{"type":"text","value":"note"}"#,
            r#"{"type":"circle","center":[0,0],"radius":1,"layer":"important"}"#,
        ] {
            assert!(serde_json::from_str::<Shape>(s).is_err());
        }
    }
}
