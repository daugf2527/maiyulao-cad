//! Sources that SWC really parses, at nesting depths real programs reach.
//!
//! The hosts run scripts on 8 MiB worker threads (the MCP workers, the Python
//! pool and the CLI Rayon pool). libtest gives each test only a 2 MiB thread,
//! and in an unoptimised test build SWC's recursive descent plus the
//! compiler's AST walk spend tens of KiB per bracket level, so parsing even
//! 64 nested brackets there can overflow and abort the whole test binary with
//! SIGABRT. These checks therefore run on a thread sized like a script worker.
//! They live outside `src` because the VM crate itself must not touch
//! `std::thread` (P2-WASM-PORTABLE-VM, #783). Sources nested past the limit
//! are refused before parsing and are tested on the small default stack in
//! `src/tests.rs`.

use cad_vm::{CadVm, NoopHost};
use serde_json::{Value, json};

const SCRIPT_WORKER_STACK: usize = 8 * 1024 * 1024;

fn on_script_worker_stack(body: impl FnOnce() + Send + 'static) {
    let worker = std::thread::Builder::new()
        .name("cad-vm-script-worker".to_owned())
        .stack_size(SCRIPT_WORKER_STACK)
        .spawn(body)
        .expect("spawn script worker thread");
    if let Err(panic) = worker.join() {
        std::panic::resume_unwind(panic);
    }
}

fn eval_value(source: &str, what: &str) -> Value {
    match CadVm::default().eval(source, &mut NoopHost) {
        Ok(out) => out.value,
        Err(err) => panic!("{what} must compile and run: {} {}", err.code, err.message),
    }
}

#[test]
fn ordinary_nesting_still_compiles_and_runs() {
    on_script_worker_stack(|| {
        let parens = format!("return {}1{};", "(".repeat(64), ")".repeat(64));
        assert_eq!(eval_value(&parens, "64 parens"), json!(1));
        let arrays = format!("return {}1{}.flat(Infinity)[0];", "[".repeat(64), "]".repeat(64));
        assert_eq!(eval_value(&arrays, "64 arrays"), json!(1));
        let blocks = format!("let x = 0;{}x = 2;{}return x;", "{".repeat(64), "}".repeat(64));
        assert_eq!(eval_value(&blocks, "64 blocks"), json!(2));
    });
}

#[test]
fn brackets_in_strings_templates_comments_and_regexes_do_not_nest() {
    on_script_worker_stack(|| {
        let decoys = format!(
            "const s = '{p}'; const d = \"{p}\"; const t = `{p}`; // {p}\n/* {p} */\nconst r = /{e}[(]/;\nreturn s.length + d.length + t.length + r.source.length;",
            p = "(".repeat(2000),
            e = "\\(".repeat(2000),
        );
        assert_eq!(eval_value(&decoys, "decoy brackets"), json!(10003));
    });
}
