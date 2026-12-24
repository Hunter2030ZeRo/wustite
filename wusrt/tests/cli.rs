//! Black-box tests of the installed command interface.
#![allow(
    unused_crate_dependencies,
    reason = "the tests run the CLI as a separate process"
)]
use std::process::{Command, Output};

fn fixture(name: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wrt"))
        .arg("run")
        .arg(format!("tests/fixtures/{name}"))
        .arg("--example")
        .output()
        .unwrap()
}

#[test]
fn typescript_imports_host_and_loop() {
    let out = fixture("main.ts");
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("passed"));
}

#[test]
fn rejected_entry_stops_event_loop() {
    let out = fixture("reject.mjs");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("entry failed"));
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android"))]
#[test]
fn child_inherited_json_ipc() {
    let out = fixture("child-peer.mjs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn child_stdout_and_duplex_descriptor() {
    let out = fixture("child.js");
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn commonjs_package_conditions_cycles_and_esm_identity() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("공 백");
    std::fs::create_dir_all(root.join("node_modules/dual")).unwrap();
    for (file, text) in [
        (
            "node_modules/dual/package.json",
            r#"{"name":"dual","type":"commonjs","exports":{"require":"./index.js","import":"./module.mjs"}}"#,
        ),
        ("node_modules/dual/index.js", "exports.mode='require';"),
        ("node_modules/dual/module.mjs", "export default 'import';"),
        (
            "a.cjs",
            "exports.before=1; exports.b=require('./b.cjs');exports.done=true;",
        ),
        ("b.cjs", "module.exports=require('./a.cjs').before;"),
        ("data.json", "\u{feff}{\"value\":42}"),
        (
            "retry.js",
            "if(!globalThis.seen){globalThis.seen=true;throw Error('retry')} module.exports=7;",
        ),
        (
            "entry.cjs",
            r"#!/usr/bin/env node
          if(require.main!==module || module.id!=='.' || module.loaded || this!==exports) throw Error('main');
          if(__filename!==process.argv[1] || __dirname!==module.path) throw Error('paths');
          if(require('dual').mode!=='require' || module.require('./data').value!==42) throw Error('resolution');
          const a=require('./a.cjs');
          if(a.b!==1 || require.cache[require.resolve('./a.cjs')].exports!==a) throw Error('cycle');
          try {require('./retry')} catch(e){ if(e.message!=='retry')throw e; }
          if(require('./retry')!==7 || !module.children.every(m=>m.loaded)) throw Error('failed cache');
          console.log('passed');
        ",
        ),
        (
            "entry.mjs",
            r"
          import Module,{createRequire,isBuiltin,builtinModules} from 'node:module';
          import {fileURLToPath,pathToFileURL} from 'node:url';
          import mode from 'dual';
          import a,{done} from './a.cjs';
          import data from './data.json';
          const r=createRequire(import.meta.url);
          if(!import.meta.main || fileURLToPath(import.meta.url)!==import.meta.filename || pathToFileURL(import.meta.filename).href!==import.meta.url)throw Error('metadata');
          if(createRequire(new URL(import.meta.url))('module')!==Module || !isBuiltin('node:module') || !builtinModules.includes('module'))throw Error('module');
          if(mode!=='import'|| r('dual').mode!=='require' || r('./a.cjs')!==a || !done || r('./data')!==data) throw Error('identity');
          if(r.resolve('node:module')!=='node:module' || r.resolve.paths('process')!==null)throw Error('resolve');
          for (const [name,code] of [['./missing','MODULE_NOT_FOUND'],['./entry.mjs','ERR_REQUIRE_ESM']]){
            try {r(name);throw Error(name)}catch(e){if(e.code!==code)throw e}
          }
          console.log('passed');
        ",
        ),
    ] {
        std::fs::write(root.join(file), text).unwrap();
    }
    for entry in ["entry.cjs", "entry.mjs"] {
        let out = Command::new(env!("CARGO_BIN_EXE_wrt"))
            .arg("run")
            .arg(root.join(entry))
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("passed"),
            "{entry}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ffi_defaults_to_enabled_and_preserves_native_representations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.so");
    assert!(
        Command::new("cc")
            .args(["-shared", "-fPIC", "tests/fixtures/ffi.c", "-o"])
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let denied = Command::new(env!("CARGO_BIN_EXE_wrt"))
        .args(["run", "--deny-ffi", "tests/fixtures/ffi.mjs"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        !denied.status.success() && String::from_utf8_lossy(&denied.stderr).contains("--deny-ffi")
    );
    let out = Command::new(env!("CARGO_BIN_EXE_wrt"))
        .args(["run", "tests/fixtures/ffi.mjs"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("passed"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn package_exports_are_preserved_with_and_without_ffi() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    // This version used to trigger a host-side replacement.
    let package = root.join("node_modules/@opentui/core");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"@opentui/core","version":"0.9.17","type":"module","exports":"./entry.mjs"}"#,
    )
    .unwrap();
    std::fs::write(package.join("entry.mjs"), "export const marker = {};").unwrap();
    let entry = root.join("check.mjs");
    std::fs::write(
        &entry,
        r"
        import { marker } from '@opentui/core';
        import { marker as local } from './node_modules/@opentui/core/entry.mjs';
        if (marker !== local || (await import('@opentui/core')).marker !== local)
            throw Error('package was replaced or evaluated twice');
    ",
    )
    .unwrap();
    for flag in [None, Some("--allow-ffi"), Some("--deny-ffi")] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrt"));
        cmd.arg("run");
        cmd.args(flag);
        let out = cmd.arg(&entry).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn unsupported_builtin_identifies_the_importer() {
    let temp = tempfile::tempdir().unwrap();
    let entry = temp.path().join("unknown.mjs");
    std::fs::write(&entry, "import 'node:unknown-test-module';").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_wrt"))
        .arg("run")
        .arg(entry)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        error.contains("unsupported built-in module node:unknown-test-module"),
        "{error}"
    );
    assert!(error.contains("unknown.mjs"), "{error}");
}

#[cfg(target_os = "linux")]
#[test]
fn os_builtin_shares_live_host_queries() {
    let out = fixture("os.mjs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn node_path_events_and_buffer() {
    for (name, count) in [("path.mjs", 46), ("events.mjs", 24), ("buffer.mjs", 61)] {
        let out = fixture(name);
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let values: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(values.len(), count);
        if name == "events.mjs" {
            assert_eq!(
                serde_json::Value::Array(values),
                serde_json::json!([
                    10,
                    3,
                    true,
                    true,
                    "p",
                    "f1",
                    "f1",
                    "f2",
                    true,
                    true,
                    false,
                    "a",
                    "f4",
                    "a",
                    "monitorx",
                    "x",
                    [1, 2],
                    0,
                    [3],
                    [4],
                    "ABORT_ERR",
                    0,
                    0,
                    "rejected"
                ])
            );
        } else if name == "buffer.mjs" {
            assert_eq!(values[0], "41ed959ceab880f09f8eb500efbbbf");
            assert_eq!(values[39], 14);
            assert_eq!(values[45], "18446744073709551615");
            assert_eq!(
                &values[55..],
                &serde_json::json!([2, 7, 7, true, 0, 9]).as_array().unwrap()[..]
            );
        } else {
            assert_eq!(values[2][1], "//");
            assert_eq!(values[5][3], ".config");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn fs_sync_callbacks_and_promises_share_binary_files() {
    let temp = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_wrt"))
        .args(["run", "tests/fixtures/fs.mjs"])
        .arg(temp.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let values: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(values[12], "00ff74657374");
    assert_eq!(values[17], "한글");
    assert_eq!(values[19][0], "EEXIST");
    assert_eq!(values[20][0], "ENOENT");
    assert_eq!(values[23], "00ff74657374");
    assert_eq!(values[30], "00ff6f6b");
    assert_eq!(values[31], "EBADF");
    assert_eq!(values[34], "234bc");
    assert_eq!(values[35], "EEXIST");
    assert_eq!(values[36], "ABORT_ERR");
    assert_eq!(values[37], "234bc");
    assert!(temp.path().read_dir().unwrap().next().is_none());
}

#[test]
fn incremental_hash_and_random_buffer_ranges() {
    let out = fixture("crypto.mjs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let values: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        values[1],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(values[1], values[3]);
    assert_eq!(values[17], "2a2a2a");
    assert_eq!(values[18], "2a2a2a");
    assert_eq!(values[21], true);
    assert_eq!(values[22], false);
    assert_eq!(values[24], true);
    assert_eq!(values[25], -7);
}

#[test]
fn utility_adapters_formatting_and_console_streams() {
    let out = fixture("util.mjs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let values: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(values[4], 7);
    assert_eq!(values[5], 42);
    assert_eq!(values[6], 6);
    assert_eq!(values[7][0], "ERR_FALSY_VALUE_REJECTION");
    assert_eq!(values[20], "v=5\ngroup\n  n: 1\n  n: 2\n");
    assert_eq!(values[21], "warning\nAssertion failed: bad\n");
}

#[test]
fn streams_decode_split_characters_and_drain() {
    let out = fixture("stream.mjs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            true,
            true,
            "한a🎵",
            "한a🎵",
            "7ZWcYfCfjrU=",
            false,
            0,
            [["ab", "buffer"], ["c", "buffer"], ["d", "buffer"], "end"],
            true,
            [1, 2, 3],
            "fail"
        ])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn stdio_streams_preserve_binary_pipe_data() {
    use std::{io::Write as _, process::Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrt"))
        .args(["run", "tests/fixtures/tty.mjs"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let bytes = b"hello\x00\xff";
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, bytes);
}

#[test]
fn abort_deadline_runs_while_active_but_does_not_hold_process_open() {
    let out = fixture("deadlines.mjs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "TimeoutError");
}
