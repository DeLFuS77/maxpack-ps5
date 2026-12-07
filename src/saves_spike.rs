//! SPIKE, not for release: `GET /api/saves_spike?step=N` runs one savedata test step of `ps5/saves_spike.c`
//! and answers its JSON log. Reads the user's saves, writes only under /data/maxpack/spike/.

use std::ffi::{c_char, c_int, CString};

extern "C" {
    fn mp_spike_step(step: c_int, uid: *const c_char, tid: *const c_char, dir: *const c_char, elev: c_int,
        out: *mut c_char, cap: usize) -> c_int;
}

/// Steps run one at a time: two mounts at the same mount point would collide.
static RUN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v))
}

/// Letters, digits and `_` only (1 to 32): a user id in hex, a title id, a save's directory name.
fn word(v: &str) -> bool {
    (1..=32).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// (HTTP status, JSON body).
pub fn handle(query: &str) -> (u16, String) {
    let step: i32 = match param(query, "step").and_then(|s| s.parse().ok()) {
        Some(s) if (1..=6).contains(&s) => s,
        _ => return (400, r#"{"error":"expected step=1..6"}"#.into()),
    };
    let uid = param(query, "uid").unwrap_or("11dcf0c6");
    let tid = param(query, "tid").unwrap_or("PPSA01325");
    let dir = param(query, "dir").unwrap_or("sce_sdmemory");
    if ![uid, tid, dir].iter().all(|v| word(v)) {
        return (400, r#"{"error":"uid, tid and dir: letters, digits and _ only"}"#.into());
    }
    let elev = param(query, "elev") == Some("1");
    let (uid, tid, dir) = (CString::new(uid).unwrap(), CString::new(tid).unwrap(), CString::new(dir).unwrap());
    let _one = RUN.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = vec![0u8; 4 << 20];
    let r = unsafe {
        mp_spike_step(step, uid.as_ptr(), tid.as_ptr(), dir.as_ptr(), elev as c_int, out.as_mut_ptr().cast(), out.len())
    };
    let end = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    let body = String::from_utf8_lossy(&out[..end]).into_owned();
    log!("saves_spike: step {step} (elev {elev}) answered {} bytes, {r}", body.len());
    if r < 0 {
        return (500, format!(r#"{{"error":"answer too long","partial":{}}}"#, serde_json::Value::String(body)));
    }
    (200, body)
}
