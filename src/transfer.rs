//! Transfer a save to another console (DESIGN.md "Transfer to another console"). Step 1: `POST /api/transfer/derive`
//! derives a Data Transfer session key pair through the console's own /dev/ncdt device (ps5/transfer.c) — the keys
//! the MaxPack PC app needs to pose as the source console. The 32-byte input (the two handshake values) comes as hex
//! in the `in` query parameter; the 40-byte output comes back as hex with a diagnosis. Reached only by the console's
//! own browser or the PC behind the receive switch (web::saves_route's gate), never open to the network.
use maxpack_logic::transfer::{hex_to_bytes, to_hex, DERIVE_INPUT, DERIVE_OUTPUT};
use serde_json::{json, Value};
use std::ffi::c_char;

extern "C" {
    fn mp_transfer_derive(input: *const u8, out: *mut u8, diag: *mut c_char, cap: usize) -> i32;
    fn mp_transfer_shellcore_pid() -> i32;
}

/// `POST /api/transfer/derive`: derive a session key pair from `?in=<64 hex>` (client then server handshake values).
pub fn derive(query: &str) -> (u16, Value) {
    use maxpack_logic::receive::query_param;
    let Some(input) = hex_to_bytes(query_param(query, "in").unwrap_or(""), DERIVE_INPUT) else {
        return (400, json!({"ok": false, "code": "bad_request", "detail": "expected in=<64 hex>"}));
    };
    let mut out = [0u8; DERIVE_OUTPUT];
    let mut diag = vec![0u8; 256];
    let r = unsafe { mp_transfer_derive(input.as_ptr(), out.as_mut_ptr(), diag.as_mut_ptr().cast(), diag.len()) };
    let end = diag.iter().position(|&b| b == 0).unwrap_or(diag.len());
    let diag_v: Value = serde_json::from_slice(&diag[..end]).unwrap_or(Value::Null);
    if r == 0 {
        (200, json!({"ok": true, "out": to_hex(&out), "diag": diag_v}))
    } else {
        (200, json!({"ok": false, "code": "derive_failed", "diag": diag_v}))
    }
}

/// `GET /api/transfer/shellcore`: the SceShellCore pid, for diagnosis.
pub fn shellcore() -> (u16, Value) {
    let pid = unsafe { mp_transfer_shellcore_pid() };
    (200, json!({"ok": pid >= 0, "pid": pid}))
}
