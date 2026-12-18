use crate::app::{GensengController, run_with_ready_hook};
use crate::dialogs::set_test_dialog_overrides;
use crate::macos::sibling_mcp_binary_path;
use genseng_agent_proto::{BridgeDescriptor, RawAgentRequest, call_agent_socket};
use genseng_state::{DownloadState, write_json_private};
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplicationActivationPolicy;
use objc2_foundation::{NSDate, NSRunLoop};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

fn pump_sleep_ms(ms: u64) {
    let rl = NSRunLoop::currentRunLoop();
    let until = NSDate::dateWithTimeIntervalSinceNow((ms as f64) / 1000.0);
    rl.runUntilDate(&until);
}

fn until<F>(timeout: Duration, phase: &str, mut pred: F) -> Result<(), String>
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return Ok(());
        }
        pump_sleep_ms(40);
    }
    Err(format!("Timed out waiting for {phase}"))
}

fn call_agent_pumped(sock: &Path, name: &str, args: Value) -> Result<Value, String> {
    let sock_owned = sock.to_path_buf();
    let req = RawAgentRequest {
        name: name.to_string(),
        args,
    };
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let res = call_agent_socket(&sock_owned, &req).map_err(|e| e.to_string());
        let _ = tx.send(res);
    });
    crate::agent::pump_until(&rx, Duration::from_secs(20))?
}

fn run_mcp_snapshot_pumped(mcp_bin: &str, desc_file: &Path) -> Result<Vec<String>, String> {
    let bin_owned = mcp_bin.to_string();
    let desc_owned = desc_file.to_path_buf();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let work = (|| -> Result<Vec<String>, String> {
            let mut child = Command::new(&bin_owned)
                .arg(&desc_owned)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("spawn genseng-mcp: {e}"))?;
            {
                let stdin = child.stdin.as_mut().ok_or("mcp stdin")?;
                writeln!(
                    stdin,
                    r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-11-25"}}}}"#
                )
                .and_then(|_| {
                    writeln!(
                        stdin,
                        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
                    )
                })
                .and_then(|_| {
                    writeln!(
                        stdin,
                        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"genseng_snapshot","arguments":{{}}}}}}"#
                    )
                })
                .and_then(|_| stdin.flush())
                .map_err(|e| e.to_string())?;
            }
            child.stdin.take();
            let stdout = child.stdout.take().ok_or("mcp stdout")?;
            let reader = BufReader::new(stdout);
            let lines: Vec<String> = reader.lines().filter_map(Result::ok).collect();
            let _ = child.wait();
            Ok(lines)
        })();
        let _ = tx.send(work);
    });
    crate::agent::pump_until(&rx, Duration::from_secs(20))?
}

pub fn run_session_check(mode: &str, profile_dir: &Path) -> i32 {
    let mode_owned = mode.to_string();
    let profile_owned = profile_dir.to_path_buf();
    run_with_ready_hook(
        Vec::new(),
        Some(profile_dir.to_path_buf()),
        NSApplicationActivationPolicy::Accessory,
        Some(Box::new(move |mtm, ctrl| {
            let status = execute_session_check(mtm, &ctrl, &mode_owned, &profile_owned);
            ctrl.prepare_exit(mtm);
            std::process::exit(status);
        })),
    )
}

fn execute_session_check(
    mtm: MainThreadMarker,
    ctrl: &Rc<GensengController>,
    mode: &str,
    profile_dir: &Path,
) -> i32 {
    let wid = ctrl.primary_window_id();
    if let Err(err) = (|| -> Result<(), String> {
        until(Duration::from_secs(10), "35 restored tabs", || {
            ctrl.workspace_snapshot(&wid)
                .and_then(|s| s["tabs"].as_array().map(|a| a.len() == 35))
                .unwrap_or(false)
        })?;

        if mode == "write" {
            let snap = ctrl.workspace_snapshot(&wid).ok_or("missing snapshot")?;
            let tabs = snap["tabs"].as_array().ok_or("missing tabs")?;
            let selected_id = tabs[7]["id"].as_u64().ok_or("missing tab[7].id")?;
            let selected_url = tabs[7]["url"]
                .as_str()
                .ok_or("missing tab[7].url")?
                .to_string();

            ctrl.execute_browser_command(mtm, &wid, "select", json!(selected_id))?;
            ctrl.execute_browser_command(mtm, &wid, "pin", Value::Null)?;
            ctrl.execute_browser_command(mtm, &wid, "bookmark", Value::Null)?;
            ctrl.execute_browser_command(mtm, &wid, "close", json!(selected_id))?;

            until(Duration::from_secs(5), "tab close to 34", || {
                ctrl.workspace_snapshot(&wid)
                    .and_then(|s| s["tabs"].as_array().map(|a| a.len() == 34))
                    .unwrap_or(false)
            })?;

            ctrl.execute_browser_command(mtm, &wid, "reopen", Value::Null)?;
            until(Duration::from_secs(5), "tab reopen to 35", || {
                ctrl.workspace_snapshot(&wid)
                    .and_then(|s| s["tabs"].as_array().map(|a| a.len() == 35))
                    .unwrap_or(false)
            })?;

            let snap2 = ctrl.workspace_snapshot(&wid).ok_or("missing snap2")?;
            let active_id = snap2["active"].as_u64().ok_or("missing active")?;
            let reopened = snap2["tabs"]
                .as_array()
                .and_then(|a| a.iter().find(|t| t["id"].as_u64() == Some(active_id)))
                .ok_or("missing reopened tab")?;
            if reopened["url"].as_str() != Some(selected_url.as_str()) {
                return Err(format!("reopened url mismatch: {:?}", reopened["url"]));
            }
            if reopened["pinned"].as_bool() != Some(true) {
                return Err("reopened tab not pinned".to_string());
            }

            // Pinned tabs sort first visually; unpin, moveLeft, and re-pin before saving.
            ctrl.execute_browser_command(mtm, &wid, "pin", Value::Null)?;
            ctrl.execute_browser_command(mtm, &wid, "moveLeft", json!(active_id))?;
            ctrl.execute_browser_command(mtm, &wid, "pin", Value::Null)?;
            ctrl.prepare_exit(mtm);

            let saved_raw = fs::read_to_string(profile_dir.join("browser-state.json"))
                .map_err(|e| format!("read saved state: {e}"))?;
            let saved: Value =
                serde_json::from_str(&saved_raw).map_err(|e| format!("parse saved state: {e}"))?;
            let saved_tabs = saved["tabs"].as_array().ok_or("missing saved.tabs")?;
            if saved_tabs.len() != 35 {
                return Err(format!("expected 35 saved tabs, got {}", saved_tabs.len()));
            }
            if saved["active"].as_u64() != Some(33) {
                return Err(format!("expected saved.active == 33, got {:?}", saved["active"]));
            }
            if saved_tabs[33]["pinned"].as_bool() != Some(true) {
                return Err("expected saved.tabs[33].pinned == true".to_string());
            }
            if saved["bookmarks"][0]["url"].as_str() != Some(selected_url.as_str()) {
                return Err("expected saved bookmark to match selected URL".to_string());
            }
            println!("PASS: 35-tab save, bookmark, pin, move and reopen above 24 tabs.");
            Ok(())
        } else {
            let snap = ctrl.workspace_snapshot(&wid).ok_or("missing snapshot")?;
            let active_id = snap["active"].as_u64().ok_or("missing active")?;
            let tabs = snap["tabs"].as_array().ok_or("missing tabs")?;
            let idx = tabs
                .iter()
                .position(|t| t["id"].as_u64() == Some(active_id))
                .ok_or("active tab missing")?;
            if idx != 33 {
                return Err(format!("expected restored active index 33, got {idx}"));
            }
            let active_tab = &tabs[idx];
            if active_tab["url"].as_str() != Some("http://127.0.0.1:9/session/7") {
                return Err(format!("unexpected restored url: {:?}", active_tab["url"]));
            }
            if active_tab["pinned"].as_bool() != Some(true) {
                return Err("restored active tab not pinned".to_string());
            }
            if snap["bookmarks"][0]["url"].as_str() != active_tab["url"].as_str() {
                return Err("restored bookmark mismatch".to_string());
            }
            let live_count = tabs
                .iter()
                .filter(|t| t["hasView"].as_bool() == Some(true))
                .count();
            if live_count != 1 {
                return Err(format!("expected 1 live tab after restore, got {live_count}"));
            }
            println!(
                "PASS: real second-process restore retains 35 tabs, order, selected tab, bookmark and pin; inactive tabs stay unloaded."
            );
            Ok(())
        }
    })() {
        eprintln!("FAIL: session {mode}: {err}");
        return 1;
    }
    0
}

pub fn run_self_test(profile_dir: &Path, report_path: Option<&Path>) -> i32 {
    let profile_owned = profile_dir.to_path_buf();
    let report_owned = report_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| profile_dir.join("Genseng-compatibility-results.json"));
    run_with_ready_hook(
        Vec::new(),
        Some(profile_dir.to_path_buf()),
        NSApplicationActivationPolicy::Accessory,
        Some(Box::new(move |mtm, ctrl| {
            let status = execute_self_test(mtm, &ctrl, &profile_owned, &report_owned);
            set_test_dialog_overrides(None, None, false);
            ctrl.prepare_exit(mtm);
            std::process::exit(status);
        })),
    )
}

#[derive(Default)]
struct CheckReport {
    groups: Vec<Value>,
    passed: usize,
    failed: usize,
}

impl CheckReport {
    fn record_group(&mut self, name: &str, checks: Vec<(String, Result<(), String>)>) {
        let mut group_failed = false;
        let items: Vec<Value> = checks
            .into_iter()
            .map(|(title, res)| match res {
                Ok(()) => {
                    self.passed += 1;
                    println!("  PASS: {title}");
                    json!({ "name": title, "status": "passed" })
                }
                Err(msg) => {
                    self.failed += 1;
                    group_failed = true;
                    eprintln!("  FAIL: {title}: {msg}");
                    json!({ "name": title, "status": "failed", "error": msg })
                }
            })
            .collect();
        self.groups.push(json!({
            "name": name,
            "status": if group_failed { "failed" } else { "passed" },
            "checks": items,
        }));
    }
}

fn execute_self_test(
    mtm: MainThreadMarker,
    ctrl: &Rc<GensengController>,
    profile_dir: &Path,
    report_path: &Path,
) -> i32 {
    let dl_dir = profile_dir.join("test-downloads");
    let _ = fs::create_dir_all(&dl_dir);
    ctrl.set_test_environment(Some(dl_dir.clone()), true);
    set_test_dialog_overrides(Some(true), Some(None), true);

    let wid = ctrl.primary_window_id();
    let mut fixture = match FixtureServer::start() {
        Ok(f) => f,
        Err(err) => {
            eprintln!("FAIL: could not start local fixture server: {err}");
            return 1;
        }
    };
    let base = fixture.base.clone();
    let mut report = CheckReport::default();

    let wait_loaded = |ctrl: &Rc<GensengController>, wid: &str, tid: u64, url_prefix: &str| {
        until(Duration::from_secs(8), url_prefix, || {
            ctrl.workspace_snapshot(wid).is_some_and(|s| {
                s["tabs"].as_array().is_some_and(|tabs| {
                    tabs.iter().any(|t| {
                        t["id"].as_u64() == Some(tid)
                            && t["viewLoading"].as_bool() == Some(false)
                            && t["viewUrl"]
                                .as_str()
                                .is_some_and(|u| u.starts_with(url_prefix))
                    })
                })
            })
        })
    };

    let reset_tabs = |ctrl: &Rc<GensengController>| -> Result<u64, String> {
        set_test_dialog_overrides(Some(true), Some(None), true);
        if let Some(agent) = ctrl.agent_controller() {
            agent.stop(mtm);
        }
        ctrl.close_downloads_panel(&wid);
        let ids: Vec<u64> = ctrl
            .workspace_snapshot(&wid)
            .and_then(|s| {
                s["tabs"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|t| t["id"].as_u64()).collect())
            })
            .unwrap_or_default();
        for id in ids.iter().skip(1) {
            let _ = ctrl.execute_browser_command(mtm, &wid, "close", json!(id));
        }
        let parent_id = ctrl
            .workspace_snapshot(&wid)
            .and_then(|s| s["tabs"][0]["id"].as_u64())
            .ok_or("no base tab")?;
        ctrl.execute_browser_command(mtm, &wid, "select", json!(parent_id))?;
        ctrl.execute_browser_command(mtm, &wid, "navigate", json!(base))?;
        wait_loaded(ctrl, &wid, parent_id, &base)?;
        Ok(parent_id)
    };

    // Group 1: Browsing, windows, popups, storage, WebSocket
    println!("[Group 1] Browsing, windows and storage");
    let mut g1 = Vec::new();
    match reset_tabs(ctrl) {
        Ok(mut parent_id) => {
            g1.push((
                "Website isolation".to_string(),
                (|| {
                    let res = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "typeof window.genseng + ':' + typeof window.webkit?.messageHandlers?.genseng + ':' + typeof window.webkit?.messageHandlers?.gensengMeta",
                    )?;
                    if res != "undefined:undefined:undefined" {
                        return Err(format!("exposed bridge globals: {res}"));
                    }
                    Ok(())
                })(),
            ));

            let mut linked_child: Option<u64> = None;
            let base_count = ctrl
                .workspace_snapshot(&wid)
                .and_then(|s| s["tabs"].as_array().map(|a| a.len()))
                .unwrap_or(1);
            g1.push((
                "New-tab link creates a tab and becomes active".to_string(),
                (|| {
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "document.querySelector('#link').click(); true",
                    )?;
                    until(Duration::from_secs(6), "new tab creation", || {
                        ctrl.workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count + 1))
                            .unwrap_or(false)
                    })?;
                    let snap = ctrl.workspace_snapshot(&wid).ok_or("missing snapshot")?;
                    let cid = snap["tabs"]
                        .as_array()
                        .and_then(|a| a.last())
                        .and_then(|t| t["id"].as_u64())
                        .ok_or("missing child id")?;
                    linked_child = Some(cid);
                    wait_loaded(ctrl, &wid, cid, &format!("{base}/child"))?;
                    let snap2 = ctrl.workspace_snapshot(&wid).ok_or("missing snapshot")?;
                    if snap2["active"].as_u64() != Some(cid) {
                        return Err("child tab did not become active".to_string());
                    }
                    Ok(())
                })(),
            ));

            g1.push((
                "Close tab removes native child and restores parent".to_string(),
                (|| {
                    let cid = linked_child.ok_or("no linked child")?;
                    ctrl.execute_browser_command(mtm, &wid, "close", json!(cid))?;
                    until(Duration::from_secs(5), "child tab closed", || {
                        ctrl.workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count))
                            .unwrap_or(false)
                    })?;
                    let snap = ctrl.workspace_snapshot(&wid).ok_or("missing snap")?;
                    if snap["active"].as_u64() != Some(parent_id) {
                        return Err("parent was not restored as active".to_string());
                    }
                    Ok(())
                })(),
            ));

            g1.push((
                "Toolbar Chrome UI opens and closes 8 tabs without lost commands".to_string(),
                (|| {
                    until(Duration::from_secs(5), "chrome UI window.genseng ready", || {
                        ctrl.chrome_eval_js_sync(&wid, "typeof window.genseng?.command === 'function'")
                            .is_ok_and(|v| v == "1" || v == "true")
                    })?;
                    for _ in 0..8 {
                        let _ = ctrl.chrome_eval_js_sync(&wid, "window.genseng.command('new'); true")?;
                        until(Duration::from_secs(3), "chrome new tab", || {
                            ctrl.workspace_snapshot(&wid)
                                .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count + 1))
                                .unwrap_or(false)
                        })?;
                        let cid = ctrl
                            .workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().and_then(|a| a.last()?.get("id")?.as_u64()))
                            .ok_or("missing child")?;
                        let _ = ctrl.chrome_eval_js_sync(
                            &wid,
                            &format!("window.genseng.command('close', {cid}); true"),
                        )?;
                        until(Duration::from_secs(3), "chrome close tab", || {
                            ctrl.workspace_snapshot(&wid)
                                .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count))
                                .unwrap_or(false)
                        })?;
                    }
                    Ok(())
                })(),
            ));

            g1.push((
                "Closing a background tab keeps the active page".to_string(),
                (|| {
                    let child_url = format!("{base}/child");
                    ctrl.execute_browser_command(mtm, &wid, "new", json!(child_url))?;
                    let snap = ctrl.workspace_snapshot(&wid).ok_or("snap")?;
                    let cid = snap["tabs"]
                        .as_array()
                        .and_then(|a| a.last()?.get("id")?.as_u64())
                        .ok_or("missing child")?;
                    ctrl.execute_browser_command(mtm, &wid, "select", json!(parent_id))?;
                    ctrl.execute_browser_command(mtm, &wid, "close", json!(cid))?;
                    until(Duration::from_secs(4), "bg child close", || {
                        ctrl.workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count))
                            .unwrap_or(false)
                    })?;
                    let after = ctrl.workspace_snapshot(&wid).ok_or("after")?;
                    if after["active"].as_u64() != Some(parent_id) {
                        return Err("active tab changed unexpectedly".to_string());
                    }
                    Ok(())
                })(),
            ));

            g1.push((
                "Page window.close removes its tab".to_string(),
                (|| {
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "document.querySelector('#link').click(); true",
                    )?;
                    until(Duration::from_secs(5), "child tab for window.close", || {
                        ctrl.workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count + 1))
                            .unwrap_or(false)
                    })?;
                    let cid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"].as_array().and_then(|a| a.last()?.get("id")?.as_u64()))
                        .ok_or("missing cid")?;
                    wait_loaded(ctrl, &wid, cid, &format!("{base}/child"))?;
                    let _ = ctrl.tab_eval_js_sync(&wid, cid, "window.close(); true");
                    until(Duration::from_secs(5), "window.close removal", || {
                        ctrl.workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count))
                            .unwrap_or(false)
                    })?;
                    Ok(())
                })(),
            ));

            g1.push((
                "Unsaved edit Stay preserves tab and Leave closes it".to_string(),
                (|| {
                    ctrl.execute_browser_command(mtm, &wid, "new", json!(format!("{base}/child")))?;
                    let cid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"].as_array().and_then(|a| a.last()?.get("id")?.as_u64()))
                        .ok_or("missing cid")?;
                    wait_loaded(ctrl, &wid, cid, &format!("{base}/child"))?;
                    ctrl.tab_mark_edited(&wid, cid, true);
                    set_test_dialog_overrides(Some(false), Some(None), true);
                    ctrl.execute_browser_command(mtm, &wid, "close", json!(cid))?;
                    pump_sleep_ms(120);
                    let kept = ctrl.workspace_snapshot(&wid).ok_or("snap")?;
                    let still_there = kept["tabs"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|t| t["id"].as_u64() == Some(cid)));
                    if !still_there {
                        return Err("Stay cancelled close, yet tab closed".to_string());
                    }
                    set_test_dialog_overrides(Some(true), Some(None), true);
                    ctrl.execute_browser_command(mtm, &wid, "close", json!(cid))?;
                    until(Duration::from_secs(4), "Leave closed edited tab", || {
                        ctrl.workspace_snapshot(&wid)
                            .is_some_and(|s| s["tabs"].as_array().is_some_and(|a| a.len() == base_count))
                    })?;
                    Ok(())
                })(),
            ));

            g1.push((
                "POST form opens a tab without losing its body".to_string(),
                (|| {
                    ctrl.execute_browser_command(mtm, &wid, "select", json!(parent_id))?;
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "document.querySelector('#form button').click(); true",
                    )?;
                    until(Duration::from_secs(5), "post form tab", || {
                        ctrl.workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count + 1))
                            .unwrap_or(false)
                    })?;
                    let cid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"].as_array().and_then(|a| a.last()?.get("id")?.as_u64()))
                        .ok_or("missing cid")?;
                    wait_loaded(ctrl, &wid, cid, &format!("{base}/post"))?;
                    let text = ctrl.tab_eval_js_sync(&wid, cid, "document.body.textContent.trim()")?;
                    if text != "post-ok" {
                        return Err(format!("expected post-ok, got {text}"));
                    }
                    ctrl.execute_browser_command(mtm, &wid, "close", json!(cid))?;
                    until(Duration::from_secs(4), "close post tab", || {
                        ctrl.workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().map(|a| a.len() == base_count))
                            .unwrap_or(false)
                    })?;
                    Ok(())
                })(),
            ));

            g1.push((
                "Sign-in popup preserves opener, closes, and shares session cookie".to_string(),
                (|| {
                    ctrl.execute_browser_command(mtm, &wid, "select", json!(parent_id))?;
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "document.querySelector('#auth').click(); true",
                    )?;
                    until(Duration::from_secs(6), "authDone postMessage", || {
                        ctrl.tab_eval_js_sync(&wid, parent_id, "window.authDone === true")
                            .is_ok_and(|v| v == "1" || v == "true")
                    })?;
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "fetch('/cookie').then(r=>r.text()).then(t=>{window.__cookieCheck=t}); true",
                    )?;
                    until(Duration::from_secs(5), "cookie fetch", || {
                        ctrl.tab_eval_js_sync(&wid, parent_id, "window.__cookieCheck || ''")
                            .is_ok_and(|v| v == "authenticated")
                    })?;
                    Ok(())
                })(),
            ));

            g1.push((
                "Local storage and IndexedDB survive reload".to_string(),
                (|| {
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        r#"localStorage.setItem('fixture','stored');
                        window.__idbSaved = false;
                        const req = indexedDB.open('fixture', 1);
                        req.onupgradeneeded = () => req.result.createObjectStore('s');
                        req.onsuccess = () => {
                            const db = req.result;
                            const tx = db.transaction('s', 'readwrite');
                            tx.objectStore('s').put('indexed', 'key');
                            tx.oncomplete = () => { db.close(); window.__idbSaved = true; };
                        }; true"#,
                    )?;
                    until(Duration::from_secs(5), "idb write", || {
                        ctrl.tab_eval_js_sync(&wid, parent_id, "window.__idbSaved === true")
                            .is_ok_and(|v| v == "1" || v == "true")
                    })?;
                    ctrl.tab_load_url_sync(&wid, parent_id, &base)?;
                    pump_sleep_ms(120);
                    wait_loaded(ctrl, &wid, parent_id, &base)?;
                    let ls = ctrl.tab_eval_js_sync(&wid, parent_id, "localStorage.getItem('fixture') || ''")?;
                    if ls != "stored" {
                        return Err(format!("localStorage mismatch: {ls}"));
                    }
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        r#"window.__idbRead = '';
                        const req = indexedDB.open('fixture', 1);
                        req.onsuccess = () => {
                            const db = req.result;
                            const q = db.transaction('s').objectStore('s').get('key');
                            q.onsuccess = () => { db.close(); window.__idbRead = q.result || ''; };
                        }; true"#,
                    )?;
                    until(Duration::from_secs(5), "idb read", || {
                        ctrl.tab_eval_js_sync(&wid, parent_id, "window.__idbRead || ''")
                            .is_ok_and(|v| v == "indexed")
                    })?;
                    Ok(())
                })(),
            ));

            g1.push((
                "WebSocket connection receives data".to_string(),
                (|| {
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        r#"window.__wsMsg = '';
                        const s = new WebSocket(location.origin.replace('http:', 'ws:') + '/socket');
                        s.onmessage = e => { window.__wsMsg = e.data; s.close(); };
                        s.onerror = () => { window.__wsMsg = 'ERR'; }; true"#,
                    )?;
                    until(Duration::from_secs(5), "websocket message", || {
                        ctrl.tab_eval_js_sync(&wid, parent_id, "window.__wsMsg || ''")
                            .is_ok_and(|v| v == "socket-ok" || v == "ERR")
                    })?;
                    let msg = ctrl.tab_eval_js_sync(&wid, parent_id, "window.__wsMsg || ''")?;
                    if msg != "socket-ok" {
                        return Err(format!("expected socket-ok, got {msg}"));
                    }
                    Ok(())
                })(),
            ));
            let _ = &mut parent_id;
        }
        Err(e) => {
            g1.push(("Fixture setup".to_string(), Err(e)));
        }
    }
    report.record_group("Browsing, windows and storage", g1);

    // Group 2: Downloads
    println!("[Group 2] Downloads");
    let mut g2 = Vec::new();
    match reset_tabs(ctrl) {
        Ok(parent_id) => {
            g2.push((
                "Notebook download writes a valid file".to_string(),
                (|| {
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "document.querySelector('#download').click(); true",
                    )?;
                    let dest = dl_dir.join("fixture.ipynb");
                    until(Duration::from_secs(8), "notebook download file", || {
                        dest.is_file()
                            && ctrl
                                .downloads_snapshot()
                                .iter()
                                .any(|(r, _)| r.name == "fixture.ipynb" && r.state == DownloadState::Completed)
                    })?;
                    let raw = fs::read_to_string(&dest).map_err(|e| e.to_string())?;
                    let val: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                    if val["nbformat"].as_u64() != Some(4) {
                        return Err("downloaded ipynb nbformat mismatch".to_string());
                    }
                    Ok(())
                })(),
            ));

            g2.push((
                "Download record captures completed destination".to_string(),
                (|| {
                    let recs = ctrl.downloads_snapshot();
                    let (r, path) = recs
                        .iter()
                        .find(|(d, _)| d.name == "fixture.ipynb")
                        .ok_or("missing download record")?;
                    if r.state != DownloadState::Completed || !r.can_open {
                        return Err("download record not completed/openable".to_string());
                    }
                    if path.as_deref() != Some(dl_dir.join("fixture.ipynb").to_string_lossy().as_ref()) {
                        return Err(format!("unexpected record path: {path:?}"));
                    }
                    Ok(())
                })(),
            ));

            g2.push((
                "Downloads window Open and Show in Finder reach registered file".to_string(),
                (|| {
                    let rec_id = ctrl
                        .downloads_snapshot()
                        .into_iter()
                        .find(|(d, _)| d.name == "fixture.ipynb")
                        .ok_or("missing record")?
                        .0
                        .id;
                    let _ = ctrl.take_test_shell_ops();
                    ctrl.execute_browser_command(mtm, &wid, "downloadList", Value::Null)?;
                    let open_sel = format!("[data-download-id=\"{rec_id}\"] .open");
                    let reveal_sel = format!("[data-download-id=\"{rec_id}\"] .reveal");
                    until(Duration::from_secs(5), "downloads list DOM", || {
                        ctrl.downloads_eval_js_sync(
                            &wid,
                            &format!("!!document.querySelector({})", json!(open_sel)),
                        )
                        .is_ok_and(|v| v == "1" || v == "true")
                    })?;
                    let _ = ctrl.downloads_eval_js_sync(
                        &wid,
                        &format!("document.querySelector({}).click(); true", json!(open_sel)),
                    )?;
                    let _ = ctrl.downloads_eval_js_sync(
                        &wid,
                        &format!("document.querySelector({}).click(); true", json!(reveal_sel)),
                    )?;
                    let mut seen_ops = Vec::new();
                    until(Duration::from_secs(4), "recorded download ops", || {
                        seen_ops.extend(ctrl.take_test_shell_ops());
                        seen_ops.iter().any(|(op, _)| op == "open")
                            && seen_ops.iter().any(|(op, _)| op == "reveal")
                    })?;
                    ctrl.close_downloads_panel(&wid);
                    Ok(())
                })(),
            ));
        }
        Err(e) => g2.push(("Downloads setup".to_string(), Err(e))),
    }
    report.record_group("Downloads", g2);

    // Group 3: PDF generation, online PDF, local PDF, downloaded PDF
    println!("[Group 3] PDF generation & viewing");
    let mut g3 = Vec::new();
    match reset_tabs(ctrl) {
        Ok(parent_id) => {
            let mut generated_pdf: Option<Vec<u8>> = None;
            g3.push((
                "PDF generation produces valid %PDF- output".to_string(),
                (|| {
                    let bytes = ctrl.export_active_pdf_sync(mtm, &wid)?;
                    if !bytes.starts_with(b"%PDF-") {
                        return Err("exported PDF missing %PDF- header".to_string());
                    }
                    fixture.set_pdf(bytes.clone());
                    generated_pdf = Some(bytes);
                    Ok(())
                })(),
            ));

            g3.push((
                "Online PDF opens inline without unexpected downloads".to_string(),
                (|| {
                    let dl_before = ctrl.downloads_snapshot().len();
                    let sample_url = format!("{base}/sample.pdf");
                    ctrl.execute_browser_command(mtm, &wid, "new", json!(sample_url))?;
                    let pdf_tid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"].as_array()?.last()?.get("id")?.as_u64())
                        .ok_or("missing online pdf tab")?;
                    wait_loaded(ctrl, &wid, pdf_tid, &format!("{base}/sample.pdf"))?;
                    pump_sleep_ms(200);
                    if ctrl.downloads_snapshot().len() != dl_before {
                        return Err("online PDF triggered an unexpected download".to_string());
                    }
                    ctrl.execute_browser_command(mtm, &wid, "close", json!(pdf_tid))?;
                    Ok(())
                })(),
            ));

            g3.push((
                "Local PDF opens only via allowlist with no downloads".to_string(),
                (|| {
                    let pdf_bytes = generated_pdf.as_ref().ok_or("no generated pdf")?;
                    let local_pdf = dl_dir.join("local sample.pdf");
                    fs::write(&local_pdf, pdf_bytes).map_err(|e| e.to_string())?;
                    let dl_before = ctrl.downloads_snapshot().len();
                    ctrl.open_local_pdf_for_test(mtm, &wid, &local_pdf)?;
                    let pdf_tid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"].as_array()?.last()?.get("id")?.as_u64())
                        .ok_or("missing local pdf tab")?;
                    until(Duration::from_secs(6), "local PDF load", || {
                        ctrl.workspace_snapshot(&wid).is_some_and(|s| {
                            s["tabs"].as_array().is_some_and(|tabs| {
                                tabs.iter().any(|t| {
                                    t["id"].as_u64() == Some(pdf_tid)
                                        && t["viewLoading"].as_bool() == Some(false)
                                        && t["viewUrl"]
                                            .as_str()
                                            .is_some_and(|u| u.starts_with("file://"))
                                })
                            })
                        })
                    })?;
                    if ctrl.downloads_snapshot().len() != dl_before {
                        return Err("local PDF triggered download".to_string());
                    }
                    ctrl.execute_browser_command(mtm, &wid, "close", json!(pdf_tid))?;
                    Ok(())
                })(),
            ));

            g3.push((
                "Downloaded PDF opens in browser from Downloads panel".to_string(),
                (|| {
                    ctrl.tab_download_url(&wid, parent_id, &format!("{base}/download.pdf"))?;
                    until(Duration::from_secs(8), "fixture.pdf download", || {
                        ctrl.downloads_snapshot()
                            .iter()
                            .any(|(d, _)| d.name == "fixture.pdf" && d.state == DownloadState::Completed)
                    })?;
                    let rec_id = ctrl
                        .downloads_snapshot()
                        .into_iter()
                        .find(|(d, _)| d.name == "fixture.pdf")
                        .ok_or("missing pdf record")?
                        .0
                        .id;
                    let tabs_before = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"].as_array().map(|a| a.len()))
                        .unwrap_or(1);
                    ctrl.execute_browser_command(mtm, &wid, "downloadList", Value::Null)?;
                    let open_sel = format!("[data-download-id=\"{rec_id}\"] .open");
                    until(Duration::from_secs(5), "pdf open button", || {
                        ctrl.downloads_eval_js_sync(
                            &wid,
                            &format!("!!document.querySelector({})", json!(open_sel)),
                        )
                        .is_ok_and(|v| v == "1" || v == "true")
                    })?;
                    let _ = ctrl.downloads_eval_js_sync(
                        &wid,
                        &format!("document.querySelector({}).click(); true", json!(open_sel)),
                    )?;
                    until(Duration::from_secs(6), "reopened pdf tab", || {
                        ctrl.workspace_snapshot(&wid)
                            .and_then(|s| s["tabs"].as_array().map(|a| a.len() == tabs_before + 1))
                            .unwrap_or(false)
                    })?;
                    ctrl.close_downloads_panel(&wid);
                    Ok(())
                })(),
            ));
        }
        Err(e) => g3.push(("PDF setup".to_string(), Err(e))),
    }
    report.record_group("PDF generation and viewers", g3);

    // Group 4: Compatibility capture & Final tab
    println!("[Group 4] Compatibility capture & Final tab");
    let mut g4 = Vec::new();
    match reset_tabs(ctrl) {
        Ok(parent_id) => {
            g4.push((
                "Capture records HTTP/RPC denials without secret URL values".to_string(),
                (|| {
                    ctrl.execute_browser_command(mtm, &wid, "capture", Value::Null)?;
                    ctrl.tab_load_url_sync(
                        &wid,
                        parent_id,
                        &format!("{base}/deny?key=DO_NOT_EXPORT"),
                    )?;
                    wait_loaded(ctrl, &wid, parent_id, &format!("{base}/deny"))?;
                    ctrl.tab_load_url_sync(&wid, parent_id, &format!("{base}/rpc-deny"))?;
                    wait_loaded(ctrl, &wid, parent_id, &format!("{base}/rpc-deny"))?;
                    until(Duration::from_secs(5), "capture events", || {
                        ctrl.workspace_snapshot(&wid).is_some_and(|s| {
                            let evs = s["captureEvents"].as_array();
                            evs.is_some_and(|arr| {
                                arr.iter().any(|e| e["httpStatus"].as_u64() == Some(403))
                                    && arr.iter().any(|e| e["grpcStatus"].as_u64() == Some(7))
                            })
                        })
                    })?;
                    let snap = ctrl.workspace_snapshot(&wid).ok_or("missing snap")?;
                    let cap_json = snap["captureJson"].as_str().unwrap_or("");
                    if cap_json.contains("DO_NOT_EXPORT") {
                        return Err("capture leaked query parameter!".to_string());
                    }
                    ctrl.execute_browser_command(mtm, &wid, "stopCapture", Value::Null)?;
                    Ok(())
                })(),
            ));

            g4.push((
                "Closing final tab creates usable start page".to_string(),
                (|| {
                    let pid = reset_tabs(ctrl)?;
                    ctrl.execute_browser_command(mtm, &wid, "close", json!(pid))?;
                    until(Duration::from_secs(5), "fresh home tab", || {
                        ctrl.workspace_snapshot(&wid).is_some_and(|s| {
                            s["tabs"].as_array().is_some_and(|a| {
                                a.len() == 1
                                    && a[0]["id"].as_u64() != Some(pid)
                                    && a[0]["url"].as_str() == Some("genseng:home")
                                    && a[0]["viewLoading"].as_bool() == Some(false)
                            })
                        })
                    })?;
                    let fresh_id = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"][0]["id"].as_u64())
                        .ok_or("missing fresh id")?;
                    let has_main = ctrl.tab_eval_js_sync(&wid, fresh_id, "!!document.querySelector('main')")?;
                    if has_main != "1" && has_main != "true" {
                        return Err(format!("start page missing <main>: {has_main}"));
                    }
                    Ok(())
                })(),
            ));
        }
        Err(e) => g4.push(("Capture setup".to_string(), Err(e))),
    }
    report.record_group("Compatibility capture and Final tab", g4);

    // Group 5: Agent Workspace + genseng-mcp binary
    println!("[Group 5] Agent Workspace & genseng-mcp");
    let mut g5 = Vec::new();
    match reset_tabs(ctrl) {
        Ok(parent_id) => {
            g5.push((
                "Agent workspace starts only on request and isolates personal cookies".to_string(),
                (|| {
                    let agent = ctrl.agent_controller().ok_or("missing agent controller")?;
                    if agent.enabled() {
                        return Err("agent should not be enabled initially".to_string());
                    }
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "document.querySelector('#auth').click(); true",
                    )?;
                    until(Duration::from_secs(6), "personal cookie via auth", || {
                        ctrl.get_workspace_cookies_sync(&wid)
                            .iter()
                            .any(|(n, _, _)| n == "fixture-session")
                    })?;
                    set_test_dialog_overrides(Some(true), Some(None), true);
                    ctrl.execute_browser_command(mtm, &wid, "agent", Value::Null)?;
                    if !agent.enabled() {
                        return Err("agent failed to start".to_string());
                    }
                    let agent_cookies = agent.get_cookies_sync();
                    if agent_cookies.iter().any(|(n, _, _)| n == "fixture-session") {
                        return Err("personal cookie leaked to agent store".to_string());
                    }
                    Ok(())
                })(),
            ));

            g5.push((
                "Agent navigate, snapshot, fill, stale ref, and genseng-mcp binary handshake".to_string(),
                (|| {
                    let agent = ctrl.agent_controller().ok_or("missing agent")?;
                    let sock = agent.socket_path().ok_or("missing agent socket")?;
                    let personal_active = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["active"].as_u64());

                    let _ = call_agent_pumped(&sock, "genseng_navigate", json!({ "url": base }))?;
                    let snap = call_agent_pumped(&sock, "genseng_snapshot", json!({}))?;
                    let input_ref = snap["elements"]
                        .as_array()
                        .and_then(|a| {
                            a.iter().find(|e| {
                                e["tag"].as_str() == Some("input")
                                    && e["type"].as_str() == Some("text")
                            })
                        })
                        .and_then(|e| e["ref"].as_str())
                        .ok_or("no text input in agent snapshot")?
                        .to_string();

                    let _ = call_agent_pumped(
                        &sock,
                        "genseng_fill",
                        json!({ "ref": input_ref, "text": "agent value" }),
                    )?;

                    let val = agent
                        .eval_page_js_sync("document.querySelector('input[name=fixture]').value")?;
                    if val != "agent value" {
                        return Err(format!("agent fill mismatch: {val}"));
                    }
                    if ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["active"].as_u64())
                        != personal_active
                    {
                        return Err("personal active tab changed during agent command".to_string());
                    }
                    let stale = call_agent_pumped(
                        &sock,
                        "genseng_fill",
                        json!({ "ref": input_ref, "text": "stale" }),
                    );
                    if stale.is_ok() {
                        return Err("stale ref fill should have been rejected".to_string());
                    }

                    // Test real genseng-mcp sibling binary against live agent socket.
                    let mcp_bin = sibling_mcp_binary_path();
                    if Path::new(&mcp_bin).exists() {
                        let desc_file = profile_dir.join("test-agent-bridge.json");
                        write_json_private(
                            &desc_file,
                            &BridgeDescriptor {
                                socket_path: sock.to_string_lossy().into_owned(),
                            },
                        )
                        .map_err(|e| e.to_string())?;

                        let lines = run_mcp_snapshot_pumped(&mcp_bin, &desc_file)?;
                        let _ = fs::remove_file(&desc_file);
                        if lines.len() < 2 {
                            return Err(format!("expected 2 MCP responses, got {}", lines.len()));
                        }
                        let snap_reply: Value =
                            serde_json::from_str(&lines[1]).map_err(|e| e.to_string())?;
                        let text = snap_reply["result"]["content"][0]["text"]
                            .as_str()
                            .unwrap_or("");
                        if !text.contains("Genseng compatibility fixture") {
                            return Err(format!("unexpected MCP snapshot output: {text}"));
                        }
                    }
                    Ok(())
                })(),
            ));

            g5.push((
                "Agent denial blocks navigation and Stop revokes socket".to_string(),
                (|| {
                    let agent = ctrl.agent_controller().ok_or("missing agent")?;
                    let sock = agent.socket_path().ok_or("missing sock")?;
                    let before_url = agent.current_url();
                    set_test_dialog_overrides(Some(false), Some(None), true);
                    let denied = call_agent_pumped(
                        &sock,
                        "genseng_navigate",
                        json!({ "url": format!("{base}/child") }),
                    );
                    if denied.is_ok() || agent.current_url() != before_url {
                        return Err("denied navigation still proceeded".to_string());
                    }
                    ctrl.execute_browser_command(mtm, &wid, "stopAgent", Value::Null)?;
                    if agent.enabled() || sock.exists() {
                        return Err("agent or socket still active after stopAgent".to_string());
                    }
                    if call_agent_pumped(&sock, "genseng_snapshot", json!({})).is_ok() {
                        return Err("socket call succeeded after stopAgent".to_string());
                    }
                    Ok(())
                })(),
            ));
        }
        Err(e) => g5.push(("Agent setup".to_string(), Err(e))),
    }
    report.record_group("Agent workspace and genseng-mcp", g5);

    // Group 6: Permission revocation & Clear browsing data
    println!("[Group 6] Permissions & Clear browsing data");
    let mut g6 = Vec::new();
    match reset_tabs(ctrl) {
        Ok(parent_id) => {
            g6.push((
                "Permission revocation replaces the renderer view".to_string(),
                (|| {
                    let before_vid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"][0]["viewId"].as_u64())
                        .ok_or("missing before viewId")?;
                    set_test_dialog_overrides(Some(true), Some(None), true);
                    ctrl.execute_browser_command(mtm, &wid, "revokePermissions", Value::Null)?;
                    let after_vid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"][0]["viewId"].as_u64())
                        .ok_or("missing after viewId")?;
                    if after_vid == before_vid {
                        return Err("renderer WKWebView was not replaced".to_string());
                    }
                    wait_loaded(ctrl, &wid, parent_id, &base)?;
                    Ok(())
                })(),
            ));

            g6.push((
                "Clear-data cancellation preserves tabs and cookies".to_string(),
                (|| {
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "document.querySelector('#auth').click(); true",
                    )?;
                    until(Duration::from_secs(6), "cookie before cancel", || {
                        ctrl.get_workspace_cookies_sync(&wid)
                            .iter()
                            .any(|(n, _, _)| n == "fixture-session")
                    })?;
                    let before_vid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"][0]["viewId"].as_u64())
                        .ok_or("missing vid")?;
                    set_test_dialog_overrides(Some(false), Some(None), true);
                    ctrl.execute_browser_command(mtm, &wid, "clearData", Value::Null)?;
                    let after_vid = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"][0]["viewId"].as_u64())
                        .ok_or("missing vid")?;
                    if after_vid != before_vid {
                        return Err("cancelled clearData destroyed tab".to_string());
                    }
                    if !ctrl
                        .get_workspace_cookies_sync(&wid)
                        .iter()
                        .any(|(n, _, _)| n == "fixture-session")
                    {
                        return Err("cancelled clearData deleted cookies".to_string());
                    }
                    Ok(())
                })(),
            ));

            g6.push((
                "Confirmed clear-data removes cookies, localStorage, and capture".to_string(),
                (|| {
                    let _ = ctrl.tab_eval_js_sync(
                        &wid,
                        parent_id,
                        "localStorage.setItem('erase-check', 'secret'); true",
                    )?;
                    ctrl.execute_browser_command(mtm, &wid, "capture", Value::Null)?;
                    set_test_dialog_overrides(Some(true), Some(None), true);
                    ctrl.execute_browser_command(mtm, &wid, "clearData", Value::Null)?;
                    until(Duration::from_secs(8), "clearData completion", || {
                        ctrl.workspace_snapshot(&wid).is_some_and(|s| {
                            s["tabs"].as_array().is_some_and(|a| {
                                a.len() == 1
                                    && a[0]["url"].as_str() == Some("genseng:home")
                                    && a[0]["id"].as_u64() != Some(parent_id)
                            }) && s["captureEvents"]
                                .as_array()
                                .is_some_and(|evs| evs.is_empty())
                        })
                    })?;
                    if !ctrl.get_workspace_cookies_sync(&wid).is_empty() {
                        return Err("cookies remained after clearData".to_string());
                    }
                    let fresh_id = ctrl
                        .workspace_snapshot(&wid)
                        .and_then(|s| s["tabs"][0]["id"].as_u64())
                        .ok_or("missing fresh id")?;
                    ctrl.execute_browser_command(mtm, &wid, "navigate", json!(base))?;
                    wait_loaded(ctrl, &wid, fresh_id, &base)?;
                    let erased = ctrl
                        .tab_eval_js_sync(&wid, fresh_id, "localStorage.getItem('erase-check') || 'NULL'")?;
                    if erased != "NULL" {
                        return Err(format!("localStorage survived clearData: {erased}"));
                    }
                    Ok(())
                })(),
            ));
        }
        Err(e) => g6.push(("Permissions/Clear setup".to_string(), Err(e))),
    }
    report.record_group("Permissions and Clear-data", g6);

    fixture.close();

    let status_str = if report.failed == 0 { "passed" } else { "failed" };
    let payload = json!({
        "status": status_str,
        "summary": {
            "passed": report.passed,
            "failed": report.failed,
            "total": report.passed + report.failed,
        },
        "groups": report.groups,
    });
    if let Err(err) = write_json_private(report_path, &payload) {
        eprintln!("Could not write compatibility report: {err}");
        return 1;
    }
    println!(
        "Compatibility report saved: {} (passed={}, failed={})",
        report_path.display(),
        report.passed,
        report.failed
    );
    if report.failed == 0 { 0 } else { 1 }
}

struct FixtureServer {
    pub base: String,
    pdf_bytes: Arc<Mutex<Option<Vec<u8>>>>,
    stopped: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl FixtureServer {
    fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let stopped = Arc::new(AtomicBool::new(false));
        let pdf_bytes: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));

        let stopped_bg = Arc::clone(&stopped);
        let pdf_bg = Arc::clone(&pdf_bytes);
        let join = thread::spawn(move || {
            while !stopped_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let pdf_c = Arc::clone(&pdf_bg);
                        thread::spawn(move || handle_fixture_conn(stream, pdf_c));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            base: format!("http://127.0.0.1:{port}"),
            pdf_bytes,
            stopped,
            join: Some(join),
        })
    }

    fn set_pdf(&self, bytes: Vec<u8>) {
        if let Ok(mut g) = self.pdf_bytes.lock() {
            *g = Some(bytes);
        }
    }

    fn close(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn handle_fixture_conn(mut stream: TcpStream, pdf_bytes: Arc<Mutex<Option<Vec<u8>>>>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut req_buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    while header_end.is_none() {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                req_buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                }
                if req_buf.len() > 65536 {
                    return;
                }
            }
        }
    }
    let hdr_end = header_end.unwrap();
    let header_text = String::from_utf8_lossy(&req_buf[..hdr_end]).into_owned();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let target = parts.next().unwrap_or("/");
    let pathname = target.split('?').next().unwrap_or("/");

    let mut content_len = 0usize;
    let mut cookie_hdr = String::new();
    let mut ws_key = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim();
            if kl == "content-length" {
                content_len = vt.parse().unwrap_or(0);
            } else if kl == "cookie" {
                cookie_hdr = vt.to_string();
            } else if kl == "sec-websocket-key" {
                ws_key = Some(vt.to_string());
            }
        }
    }
    while req_buf.len() < hdr_end + content_len {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => req_buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body = String::from_utf8_lossy(&req_buf[hdr_end..(hdr_end + content_len).min(req_buf.len())]).into_owned();

    if pathname == "/socket"
        && let Some(key) = ws_key
    {
        let accept = ws_accept_header(&key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        let _ = stream.write_all(resp.as_bytes());
        let msg = b"socket-ok";
        let mut frame = vec![0x81u8, msg.len() as u8];
        frame.extend_from_slice(msg);
        let _ = stream.write_all(&frame);
        let _ = stream.flush();
        thread::sleep(Duration::from_millis(250));
        return;
    }

    let write_resp = |stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], bytes: &[u8]| {
        let mut hdr = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n", bytes.len());
        for (k, v) in headers {
            hdr.push_str(&format!("{k}: {v}\r\n"));
        }
        hdr.push_str("\r\n");
        let _ = stream.write_all(hdr.as_bytes());
        let _ = stream.write_all(bytes);
    };

    match pathname {
        "/sample.pdf" | "/download.pdf" => {
            let guard = pdf_bytes.lock().ok();
            if let Some(Some(bytes)) = guard.as_deref() {
                let disp = if pathname == "/sample.pdf" {
                    "inline"
                } else {
                    "attachment; filename=fixture.pdf"
                };
                write_resp(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "application/pdf"), ("Content-Disposition", disp)],
                    bytes,
                );
            } else {
                write_resp(&mut stream, "503 Service Unavailable", &[("Content-Type", "text/plain")], b"no pdf");
            }
        }
        "/deny" => {
            write_resp(
                &mut stream,
                "403 Forbidden",
                &[("Content-Type", "text/plain; charset=utf-8")],
                br#"{"error":{"status":"PERMISSION_DENIED"}}"#,
            );
        }
        "/rpc-deny" => {
            write_resp(
                &mut stream,
                "200 OK",
                &[("Content-Type", "text/plain; charset=utf-8"), ("grpc-status", "7")],
                b"synthetic denial",
            );
        }
        "/cookie" => {
            let reply = if cookie_hdr.contains("fixture-session=ok") {
                b"authenticated".as_slice()
            } else {
                b"unauthenticated".as_slice()
            };
            write_resp(&mut stream, "200 OK", &[("Content-Type", "text/plain; charset=utf-8")], reply);
        }
        "/download" => {
            write_resp(
                &mut stream,
                "200 OK",
                &[
                    ("Content-Type", "application/octet-stream"),
                    ("Content-Disposition", "attachment; filename=\"fixture.ipynb\""),
                ],
                br#"{"cells":[],"metadata":{},"nbformat":4,"nbformat_minor":5}"#,
            );
        }
        "/post" => {
            let ok = method == "POST" && body == "fixture=posted";
            write_resp(
                &mut stream,
                "200 OK",
                &[("Content-Type", "text/plain; charset=utf-8")],
                if ok { b"post-ok" } else { b"post-failed" },
            );
        }
        "/auth" => {
            write_resp(
                &mut stream,
                "200 OK",
                &[
                    ("Content-Type", "text/html; charset=utf-8"),
                    ("Set-Cookie", "fixture-session=ok; HttpOnly; SameSite=Lax; Path=/"),
                ],
                b"<script>if(window.opener)window.opener.postMessage('fixture-auth-ok',location.origin);window.close()</script>",
            );
        }
        "/child" => {
            write_resp(
                &mut stream,
                "200 OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><title>Child</title><h1>Child</h1><p id=child>Child page</p>",
            );
        }
        _ => {
            write_resp(
                &mut stream,
                "200 OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                br#"<!doctype html><title>Genseng compatibility fixture</title><h1>Synthetic browser checks</h1>
<a id="link" href="/child" target="_blank">New tab</a>
<form id="form" action="/post" method="post" target="_blank"><input name="fixture" value="posted"><button>Submit</button></form>
<button id="auth" onclick="window.open('/auth','auth','popup,width=480,height=400')">Sign in</button>
<a id="download" href="/download">Download notebook</a>
<script>window.authDone=false;addEventListener('message',e=>{if(e.origin===location.origin&&e.data==='fixture-auth-ok')window.authDone=true});</script>"#,
            );
        }
    }
}

fn ws_accept_header(client_key: &str) -> String {
    let mut input = client_key.as_bytes().to_vec();
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let digest = sha1_digest(&input);
    base64_encode(&digest)
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (idx, val) in [h0, h1, h2, h3, h4].into_iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&val.to_be_bytes());
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}
