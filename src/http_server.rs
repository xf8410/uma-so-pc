//! Lightweight local HTTP diagnostics & control server on `127.0.0.1:18765`.
//! Zero external crates (`std::net::TcpListener`).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::frame_builder;
use crate::hachimi_api::{api, ura_log};
use crate::hooks;
use crate::il2cpp;
use crate::matsuri_bridge;
use crate::offsets;
use crate::platform::{self, json_escape};

const HTTP_BIND: &str = "127.0.0.1:18765";
static SERVER_STARTED: AtomicBool = AtomicBool::new(false);

pub fn start() {
    if SERVER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("ura-pc-http".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(|| {
            let listener = match TcpListener::bind(HTTP_BIND) {
                Ok(l) => {
                    let _ = l.set_nonblocking(true);
                    ura_log(3, &format!("HTTP diagnostics server listening on http://{HTTP_BIND}"));
                    l
                }
                Err(e) => {
                    ura_log(1, &format!("HTTP bind {HTTP_BIND} failed: {e}"));
                    SERVER_STARTED.store(false, Ordering::Release);
                    return;
                }
            };
            while !il2cpp::is_shutting_down() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            handle_client(stream);
                        }));
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            SERVER_STARTED.store(false, Ordering::Release);
        });
}

fn handle_client(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut buf = [0u8; 4096];
    let n = match stream.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let raw_target = first_line.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = raw_target
        .split_once('?')
        .unwrap_or((raw_target, ""));

    let (status_code, body) = route(path, query);
    let resp = format!(
        "HTTP/1.1 {status_code}\r\nContent-Type: application/json; charset=utf-8\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn route(path: &str, query: &str) -> (&'static str, String) {
    match path {
        "/" | "/health" | "/status" => {
            let (abi_mode, api_ver, has_ic) = api()
                .map(|a| (a.abi_mode, a.api_version, a.interceptor != 0))
                .unwrap_or(("none", 0, false));
            let p = platform::paths();
            let body = format!(
                r#"{{"ok":true,"plugin":"hachimi_ura_pc","version":"{}","abi":"{}","api_version":{},"interceptor":{},"enabled":{},"observe_only":{},"game_dir":"{}","base_dir":"{}","endpoints":["/health","/api/ai/status","/api/ai/matsuri","/api/ai/weightcalls","/api/ai/hooks","/api/ai/offsets","/api/ai/entry","/api/ai/deck","/api/ai/deckraw","/api/ai/frame","/api/ai/decide","/api/ai/init","/api/ai/override","/api/ai/toggle","/api/ai/observe","/api/ai/install_hooks","/debug/dumpclass?name=WorkSingleModeCharaData"]}}"#,
                env!("CARGO_PKG_VERSION"),
                abi_mode,
                api_ver,
                has_ic,
                matsuri_bridge::is_enabled(),
                matsuri_bridge::is_observe_only(),
                json_escape(&p.game_dir.to_string_lossy()),
                json_escape(&p.base_dir.to_string_lossy()),
            );
            ("200 OK", body)
        }
        "/api/ai/status" => ("200 OK", matsuri_bridge::status_json()),
        "/api/ai/matsuri" => ("200 OK", hooks::matsuri_state_json()),
        "/api/ai/weightcalls" => ("200 OK", hooks::weight_calls_json()),
        "/api/ai/hooks" => ("200 OK", hooks::hooks_status_json()),
        "/api/ai/offsets" => ("200 OK", unsafe { offsets::offsets_json() }),
        "/api/ai/entry" => ("200 OK", unsafe { hooks::entry_check_json() }),
        "/api/ai/deck" => ("200 OK", unsafe { frame_builder::deck_json() }),
        "/api/ai/deckraw" => ("200 OK", unsafe { frame_builder::deck_raw_json() }),
        "/api/ai/frame" => ("200 OK", unsafe { frame_builder::build_matsuri_frame() }),
        "/api/ai/override" => ("200 OK", matsuri_bridge::weight_override_json()),
        "/api/ai/init" => {
            let id = unsafe { frame_builder::read_identity() };
            match matsuri_bridge::init(id.uma, &id.cards, 61444) {
                Ok(()) => ("200 OK", matsuri_bridge::status_json()),
                Err(e) => (
                    "200 OK",
                    format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&e)),
                ),
            }
        }
        "/api/ai/decide" => {
            if !matsuri_bridge::ready() {
                let id = unsafe { frame_builder::read_identity() };
                if let Err(e) = matsuri_bridge::init(id.uma, &id.cards, 61444) {
                    return (
                        "200 OK",
                        format!(r#"{{"ok":false,"error":"init: {}"}}"#, json_escape(&e)),
                    );
                }
            }
            let frame = unsafe { frame_builder::build_matsuri_frame() };
            if frame.contains("\"error\"") {
                return ("200 OK", frame);
            }
            match matsuri_bridge::decide(&frame) {
                Ok(d) => {
                    let acts = d
                        .actions
                        .iter()
                        .map(|(t, s)| {
                            if s.is_nan() {
                                format!(r#"{{"tag":{t},"score":null}}"#)
                            } else {
                                format!(r#"{{"tag":{t},"score":{s:.2}}}"#)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    (
                        "200 OK",
                        format!(
                            r#"{{"ok":true,"turn":{},"kind":"{}","chosen":{},"chosen_tag":{},"desc":"{}","elapsed_ms":{},"search_backed":{},"note":"{}","actions":[{}]}}"#,
                            d.turn,
                            d.kind,
                            d.chosen,
                            d.chosen_tag,
                            json_escape(&d.action_desc),
                            d.elapsed_ms,
                            d.search_backed,
                            json_escape(&d.note),
                            acts
                        ),
                    )
                }
                Err(e) => (
                    "200 OK",
                    format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&e)),
                ),
            }
        }
        "/api/ai/toggle" => {
            let next = match query_param(query, "enabled").as_deref() {
                Some("1") | Some("true") | Some("on") => true,
                Some("0") | Some("false") | Some("off") => false,
                _ => !matsuri_bridge::is_enabled(),
            };
            matsuri_bridge::set_enabled_live(next);
            ura_log(3, &format!("HTTP toggle: enabled={next}"));
            ("200 OK", format!(r#"{{"ok":true,"enabled":{next}}}"#))
        }
        "/api/ai/observe" => {
            let next = match query_param(query, "on").as_deref() {
                Some("1") | Some("true") | Some("on") => true,
                Some("0") | Some("false") | Some("off") => false,
                _ => !matsuri_bridge::is_observe_only(),
            };
            matsuri_bridge::set_observe_only_live(next);
            ura_log(3, &format!("HTTP observe_only={next}"));
            ("200 OK", format!(r#"{{"ok":true,"observe_only":{next}}}"#))
        }
        "/api/ai/install_hooks" => {
            let ok = unsafe { hooks::install_core_hooks() };
            (
                "200 OK",
                format!(
                    r#"{{"ok":{ok},"status":{}}}"#,
                    hooks::hooks_status_json()
                ),
            )
        }
        "/debug/dumpclass" => {
            let name = query_param(query, "name")
                .or_else(|| query_param(query, "class"))
                .unwrap_or_else(|| "WorkSingleModeCharaData".to_string());
            ("200 OK", unsafe { il2cpp::dump_class_json(&name) })
        }
        _ => (
            "404 Not Found",
            format!(r#"{{"ok":false,"error":"not_found","path":"{}"}}"#, json_escape(path)),
        ),
    }
}
