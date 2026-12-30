//! Deterministic adversarial and fuzz tests for qi-runtime FFI boundaries.
//!
//! Exercises HTTP/1.1 parsing & response serialization, multipart parsing, JSON FFI,
//! SQLite parameterized FFI, Argon2id/constant-time crypto, JWT verification, and
//! weak-reference concurrency under malformed, hostile, and pseudo-random inputs.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::ptr;

use qi_runtime::stdlib::bytes_ffi::{
    qi_bytes_free, qi_bytes_from_string, qi_bytes_length, qi_bytes_to_string,
};
use qi_runtime::stdlib::crypto_ffi::{
    qi_crypto_constant_time_eq, qi_crypto_password_hash, qi_crypto_password_verify,
};
use qi_runtime::stdlib::database_ffi::{
    qi_db_close, qi_db_connect, qi_db_execute, qi_db_execute_params, qi_db_query_params,
    qi_db_transaction_commit, qi_db_transaction_execute_params, qi_db_transaction_open,
    qi_db_transaction_rollback,
};
use qi_runtime::stdlib::json_ffi::{
    qi_json_alloc_obj_array, qi_json_array_get_int, qi_json_array_get_string, qi_json_check,
    qi_json_decode, qi_json_free, qi_json_get_display, qi_json_get_string, qi_json_object_keys,
};
use qi_runtime::stdlib::jwt_ffi::{
    qi_jwt_decode_unverified, qi_jwt_sign, qi_jwt_sign_alg, qi_jwt_verify,
};
use qi_runtime::stdlib::multipart_ffi::{
    qi_multipart_body, qi_multipart_content_type, qi_multipart_count,
    qi_multipart_extract_boundary, qi_multipart_filename, qi_multipart_free, qi_multipart_name,
    qi_multipart_parse,
};
use qi_runtime::stdlib::qi_str::{rc_cstr_from_bytes, rc_cstr_release};
use qi_runtime::stdlib::rc_obj::{
    qi_obj_alloc, qi_obj_dec, qi_obj_free, qi_weak_create, qi_weak_is_alive, qi_weak_release,
    qi_weak_retain, qi_weak_upgrade,
};
use qi_runtime::stdlib::web_ffi::{
    qi_runtime_serialize_http_response, qi_runtime_serialize_http_response_ka,
    qi_web_parse_request_bytes, qi_web_parse_request_cstr, qi_web_request_body,
    qi_web_request_body_exceeds_limit, qi_web_request_headers, qi_web_request_is_complete,
    qi_web_request_method, qi_web_request_parts_free, qi_web_request_path, qi_web_request_query,
};

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_usize(&mut self, max: usize) -> usize {
        if max == 0 {
            0
        } else {
            (self.next_u64() as usize) % max
        }
    }
    fn fill_bytes(&mut self, buf: &mut [u8]) {
        for b in buf.iter_mut() {
            *b = (self.next_u64() & 0xff) as u8;
        }
    }
    fn ascii_bytes(&mut self, len: usize) -> Vec<u8> {
        let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789-_:;/\\?=&.\r\n \"'\t{}[]<>%$";
        (0..len)
            .map(|_| alphabet[self.next_usize(alphabet.len())])
            .collect()
    }
}

unsafe fn take_rc_str(p: *mut c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = CStr::from_ptr(p).to_string_lossy().into_owned();
    rc_cstr_release(p);
    s
}

fn cstr(s: &str) -> CString {
    CString::new(s).expect("test input has no interior NUL")
}

fn make_bytes_handle(s: &str) -> i64 {
    let cs = cstr(s);
    qi_bytes_from_string(cs.as_ptr())
}

fn read_and_free_bytes(handle: i64) -> String {
    let p = qi_bytes_to_string(handle);
    let s = unsafe { take_rc_str(p) };
    qi_bytes_free(handle);
    s
}

#[test]
fn fuzz_http_request_parser_and_boundaries() {
    // Null and invalid handle checks
    assert!(qi_web_parse_request_cstr(ptr::null()).is_null());
    assert!(qi_web_parse_request_bytes(-1).is_null());
    assert!(qi_web_parse_request_bytes(999_999_999).is_null());
    assert_eq!(qi_web_request_is_complete(-1), 0);
    assert_eq!(qi_web_request_body_exceeds_limit(-1, 1024), 0);
    assert_eq!(qi_web_request_body_exceeds_limit(1, -100), 0);

    // Headerless request edge case: `GET / HTTP/1.1\r\n\r\nBODY`
    let raw = cstr("GET /hello?a=1 HTTP/1.1\r\n\r\nBODY");
    let parts = qi_web_parse_request_cstr(raw.as_ptr());
    assert!(!parts.is_null());
    unsafe {
        assert_eq!(
            CStr::from_ptr(qi_web_request_method(parts))
                .to_str()
                .unwrap(),
            "GET"
        );
        assert_eq!(
            CStr::from_ptr(qi_web_request_path(parts)).to_str().unwrap(),
            "/hello"
        );
        assert_eq!(
            CStr::from_ptr(qi_web_request_query(parts))
                .to_str()
                .unwrap(),
            "a=1"
        );
        assert_eq!(
            CStr::from_ptr(qi_web_request_headers(parts))
                .to_str()
                .unwrap(),
            ""
        );
        assert_eq!(
            CStr::from_ptr(qi_web_request_body(parts)).to_str().unwrap(),
            "BODY"
        );
    }
    qi_web_request_parts_free(parts);

    // Deterministic fuzz across 1500 malformed/random HTTP requests
    let mut rng = XorShift64::new(0x5149_4854_5450_0001);
    for _ in 0..1500 {
        let len = rng.next_usize(512);
        let bytes = rng.ascii_bytes(len);
        if let Ok(cs) = CString::new(bytes.clone()) {
            let parts = qi_web_parse_request_cstr(cs.as_ptr());
            assert!(!parts.is_null());
            unsafe {
                let _ = CStr::from_ptr(qi_web_request_method(parts));
                let _ = CStr::from_ptr(qi_web_request_path(parts));
                let _ = CStr::from_ptr(qi_web_request_query(parts));
                let _ = CStr::from_ptr(qi_web_request_headers(parts));
                let _ = CStr::from_ptr(qi_web_request_body(parts));
            }
            qi_web_request_parts_free(parts);

            let bh = qi_bytes_from_string(cs.as_ptr());
            let _ = qi_web_request_is_complete(bh);
            let _ = qi_web_request_body_exceeds_limit(bh, 128);
            let p2 = qi_web_parse_request_bytes(bh);
            assert!(!p2.is_null());
            qi_web_request_parts_free(p2);
            qi_bytes_free(bh);
        }
    }
}

#[test]
fn http_response_serializer_blocks_crlf_splitting_and_sendfile_traversal() {
    // Attempt HTTP Response Splitting via status_text and headers (blank line + forged response)
    let status = cstr("OK\r\nSet-Cookie: pwn=1");
    let headers = cstr(
        "Content-Type: text/plain\r\n\r\nHTTP/1.1 200 OK\r\nEvil Header: bad\r\nX-Good: ok\r\n",
    );
    let body = cstr("hello");
    let h =
        qi_runtime_serialize_http_response(200, status.as_ptr(), headers.as_ptr(), body.as_ptr());
    let wire = read_and_free_bytes(h);

    let (head, resp_body) = wire.split_once("\r\n\r\n").expect("valid HTTP separator");
    assert_eq!(resp_body, "hello");
    assert!(
        !head.contains("\r\n\r\n"),
        "serializer must never emit blank line inside headers"
    );
    assert!(
        !head.contains("Evil Header:"),
        "invalid header name containing space must be dropped"
    );
    assert!(
        !head.contains("HTTP/1.1 200 OK\r\nHTTP/1.1"),
        "forged response line must be dropped"
    );
    assert!(head.contains("X-Good: ok"));

    // Same check through keep-alive RC-string path
    let st_rc = rc_cstr_from_bytes(b"Found\r\nX-Bad: 1");
    let hd_rc = rc_cstr_from_bytes(b"Location: /safe\r\n\r\nInjected: body\r\nBad Name: nope");
    let bd_rc = rc_cstr_from_bytes(b"");
    let h2 = qi_runtime_serialize_http_response_ka(302, st_rc, hd_rc, bd_rc, 1);
    let wire2 = read_and_free_bytes(h2);
    rc_cstr_release(st_rc);
    rc_cstr_release(hd_rc);
    rc_cstr_release(bd_rc);
    let (head2, _) = wire2.split_once("\r\n\r\n").expect("valid HTTP separator");
    assert!(head2.starts_with("HTTP/1.1 302 FoundX-Bad: 1\r\n"));
    assert!(!head2.contains("Bad Name:"));

    // Sendfile path traversal & bare-CR injection attempts must be rejected with 500
    for bad_path in [
        "X-Qi-Sendfile: /etc/../etc/passwd",
        "X-Qi-Sendfile: relative/secret.txt",
        "X-Qi-Sendfile: /tmp/ok\rX-Inject: 1",
    ] {
        let ok = cstr("OK");
        let hdr = cstr(bad_path);
        let empty = cstr("");
        let h_sf =
            qi_runtime_serialize_http_response(200, ok.as_ptr(), hdr.as_ptr(), empty.as_ptr());
        let resp = read_and_free_bytes(h_sf);
        assert!(
            resp.starts_with("HTTP/1.1 500 "),
            "unsafe sendfile `{bad_path}` must return 500, got: {resp}"
        );
    }
}

#[test]
fn fuzz_multipart_boundaries_and_dos_caps() {
    // Reject empty, null, CRLF, and oversized boundaries
    let bh = make_bytes_handle(
        "--abc\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\nhi\r\n--abc--",
    );
    assert_eq!(qi_multipart_parse(bh, ptr::null()), -1);
    assert_eq!(qi_multipart_parse(bh, cstr("").as_ptr()), -1);
    assert_eq!(qi_multipart_parse(bh, cstr("bad\r\nboundary").as_ptr()), -1);
    assert_eq!(qi_multipart_parse(bh, cstr(&"x".repeat(300)).as_ptr()), -1);
    assert_eq!(qi_multipart_parse(-1, cstr("abc").as_ptr()), -1);

    // Valid parse + out-of-bounds part queries
    let mh = qi_multipart_parse(bh, cstr("abc").as_ptr());
    assert!(mh > 0);
    assert_eq!(qi_multipart_count(mh), 1);
    assert_eq!(unsafe { take_rc_str(qi_multipart_name(mh, 0)) }, "a");
    assert_eq!(unsafe { take_rc_str(qi_multipart_name(mh, -1)) }, "");
    assert_eq!(unsafe { take_rc_str(qi_multipart_name(mh, 999)) }, "");
    assert_eq!(qi_multipart_body(mh, -1), -1);
    assert_eq!(qi_multipart_body(mh, 999), -1);
    let body_h = qi_multipart_body(mh, 0);
    assert_eq!(qi_bytes_length(body_h), 2);
    assert_eq!(read_and_free_bytes(body_h), "hi");
    qi_multipart_free(mh);
    qi_bytes_free(bh);

    // DoS cap: 1500 parts must be capped at <= 1024
    let mut huge = String::new();
    for _ in 0..1500 {
        huge.push_str("--b\r\nContent-Disposition: form-data; name=\"f\"\r\n\r\nx\r\n");
    }
    huge.push_str("--b--");
    let huge_bh = make_bytes_handle(&huge);
    let huge_mh = qi_multipart_parse(huge_bh, cstr("b").as_ptr());
    assert!(huge_mh > 0);
    assert_eq!(qi_multipart_count(huge_mh), 1024);
    qi_multipart_free(huge_mh);
    qi_bytes_free(huge_bh);

    // Oversized part header (> 64 KiB) stops cleanly
    let giant_hdr = format!("--b\r\nX-Pad: {}\r\n\r\nval\r\n--b--", "A".repeat(70_000));
    let gh_bh = make_bytes_handle(&giant_hdr);
    let gh_mh = qi_multipart_parse(gh_bh, cstr("b").as_ptr());
    assert_eq!(qi_multipart_count(gh_mh), 0);
    qi_multipart_free(gh_mh);
    qi_bytes_free(gh_bh);

    // Null / arbitrary boundary extractor fuzz
    assert_eq!(
        unsafe { take_rc_str(qi_multipart_extract_boundary(ptr::null())) },
        ""
    );
    let mut rng = XorShift64::new(0x5149_4D55_4C54_0002);
    for _ in 0..500 {
        let len = rng.next_usize(256);
        let raw = rng.ascii_bytes(len);
        if let Ok(cs) = CString::new(raw) {
            let _ = unsafe { take_rc_str(qi_multipart_extract_boundary(cs.as_ptr())) };
            let bh = qi_bytes_from_string(cs.as_ptr());
            let b_raw = cstr("fuzzB");
            let mh = qi_multipart_parse(bh, b_raw.as_ptr());
            if mh > 0 {
                let n = qi_multipart_count(mh);
                for idx in 0..n {
                    let _ = unsafe { take_rc_str(qi_multipart_name(mh, idx)) };
                    let _ = unsafe { take_rc_str(qi_multipart_filename(mh, idx)) };
                    let _ = unsafe { take_rc_str(qi_multipart_content_type(mh, idx)) };
                }
                qi_multipart_free(mh);
            }
            qi_bytes_free(bh);
        }
    }
}

#[test]
fn fuzz_json_ffi_and_overflow_guards() {
    // Null & invalid handle safety
    assert_eq!(qi_json_decode(ptr::null()), 0);
    assert_eq!(
        unsafe { take_rc_str(qi_json_get_string(-1, ptr::null())) },
        ""
    );
    assert_eq!(
        unsafe { take_rc_str(qi_json_get_display(-1, ptr::null())) },
        ""
    );
    assert_eq!(unsafe { take_rc_str(qi_json_array_get_string(-1, -5)) }, "");
    assert_eq!(qi_json_array_get_int(-1, i64::MAX), 0);
    assert_eq!(qi_json_free(-1), 0);

    // Overflow guard on qi_json_alloc_obj_array
    for bad_n in [-10i64, 0, i64::MAX, i64::MIN] {
        let arr = qi_json_alloc_obj_array(bad_n) as *mut u8;
        assert!(!arr.is_null());
        unsafe {
            assert_eq!(*(arr as *const i64), 0);
        }
        assert_eq!(qi_obj_dec(arr), 1);
        qi_obj_free(arr);
    }

    // Object keys on invalid handle returns valid empty Qi array
    let keys = qi_json_object_keys(-1) as *mut u8;
    assert!(!keys.is_null());
    unsafe {
        assert_eq!(*(keys as *const i64), 0);
    }
    assert_eq!(qi_obj_dec(keys), 1);
    qi_obj_free(keys);

    // Deeply nested JSON (should fail cleanly without stack overflow)
    let deep = format!("{}{}", "[".repeat(512), "]".repeat(512));
    let deep_cs = cstr(&deep);
    let deep_id = qi_json_decode(deep_cs.as_ptr());
    if deep_id > 0 {
        qi_json_free(deep_id);
    }

    // PRNG fuzzing of JSON decode and schema check
    let mut rng = XorShift64::new(0x5149_4A53_4F4E_0003);
    let schema = cstr(r#"{"type":"object","properties":{"a":{"type":"integer"}}}"#);
    for _ in 0..500 {
        let len = rng.next_usize(128);
        let raw = rng.ascii_bytes(len);
        if let Ok(cs) = CString::new(raw) {
            let id = qi_json_decode(cs.as_ptr());
            if id > 0 {
                let _ = unsafe { take_rc_str(qi_json_get_display(id, cstr("a").as_ptr())) };
                qi_json_free(id);
            }
            let _ = unsafe { take_rc_str(qi_json_check(cs.as_ptr(), schema.as_ptr())) };
        }
    }
}

#[test]
fn fuzz_database_ffi_boundaries_and_sqli_isolation() {
    // Null and invalid handle safety
    assert_eq!(qi_db_connect(ptr::null()), -1);
    assert_eq!(qi_db_execute(-1, ptr::null()), -1);
    assert_eq!(qi_db_close(-1), -1);
    assert!(qi_db_query_params(-1, ptr::null(), ptr::null()).is_null());

    let conn = qi_db_connect(cstr(":memory:").as_ptr());
    assert!(conn > 0);
    assert!(
        qi_db_execute(
            conn,
            cstr("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)").as_ptr()
        ) >= 0
    );

    // Malformed params JSON / non-array / nested object must return structured error, not panic
    for bad_params in ["not-json", "{}", "[{\"nested\":1}]", "[[1,2]]"] {
        let res = unsafe {
            take_rc_str(qi_db_execute_params(
                conn,
                cstr("INSERT INTO users(name) VALUES (?)").as_ptr(),
                cstr(bad_params).as_ptr(),
            ))
        };
        let v: serde_json::Value = serde_json::from_str(&res).expect("valid JSON error");
        assert_eq!(v["成功"], 0);
    }

    // SQL injection payload via parameterized query must be stored literally
    let sqli = r#"["alice'); DROP TABLE users; --"]"#;
    let ins = unsafe {
        take_rc_str(qi_db_execute_params(
            conn,
            cstr("INSERT INTO users(name) VALUES (?)").as_ptr(),
            cstr(sqli).as_ptr(),
        ))
    };
    let ins_v: serde_json::Value = serde_json::from_str(&ins).unwrap();
    assert_eq!(ins_v["成功"], 1);

    // Transaction rollback leaves table intact
    let tx = qi_db_transaction_open(conn);
    assert!(tx > 0);
    let _ = unsafe {
        take_rc_str(qi_db_transaction_execute_params(
            tx,
            cstr("INSERT INTO users(name) VALUES (?)").as_ptr(),
            cstr(r#"["rolled-back"]"#).as_ptr(),
        ))
    };
    assert_eq!(qi_db_transaction_rollback(tx), 0);
    assert_eq!(qi_db_transaction_commit(tx), -1); // closed tx cannot commit

    // Verify only the single parameterized row exists and table was not dropped
    let rows_ptr = qi_db_query_params(
        conn,
        cstr("SELECT name FROM users").as_ptr(),
        cstr("[]").as_ptr(),
    );
    assert!(!rows_ptr.is_null());
    let rows_str = unsafe { take_rc_str(rows_ptr) };
    let rows: serde_json::Value = serde_json::from_str(&rows_str).unwrap();
    let arr = rows.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "alice'); DROP TABLE users; --");

    assert_eq!(qi_db_close(conn), 0);
    assert_eq!(qi_db_close(conn), -1); // double close safe
}

#[test]
fn fuzz_crypto_and_jwt_ffi_security() {
    // Null safety
    assert_eq!(
        unsafe { take_rc_str(qi_crypto_password_hash(ptr::null())) },
        ""
    );
    assert_eq!(qi_crypto_password_verify(ptr::null(), ptr::null()), 0);
    assert_eq!(qi_crypto_constant_time_eq(ptr::null(), ptr::null()), 0);

    // Argon2id roundtrip & tampered PHC rejection
    let pw = cstr("QiLang#2026!密码");
    let wrong = cstr("QiLang#2026!密码2");
    let hash = unsafe { take_rc_str(qi_crypto_password_hash(pw.as_ptr())) };
    assert!(hash.starts_with("$argon2id$v=19$"));
    let hash_cs = cstr(&hash);
    assert_eq!(qi_crypto_password_verify(pw.as_ptr(), hash_cs.as_ptr()), 1);
    assert_eq!(
        qi_crypto_password_verify(wrong.as_ptr(), hash_cs.as_ptr()),
        0
    );
    assert_eq!(
        qi_crypto_password_verify(pw.as_ptr(), cstr("$2b$12$fakebcrypt").as_ptr()),
        0
    );

    // Constant-time compare
    assert_eq!(qi_crypto_constant_time_eq(pw.as_ptr(), pw.as_ptr()), 1);
    assert_eq!(qi_crypto_constant_time_eq(pw.as_ptr(), wrong.as_ptr()), 0);

    // JWT: null safety, i64::MAX ttl overflow safety, alg:none & malformed exp/nbf rejection
    let _ = unsafe { take_rc_str(qi_jwt_sign(ptr::null(), ptr::null(), i64::MAX)) };
    let _ = unsafe { take_rc_str(qi_jwt_verify(ptr::null(), ptr::null())) };
    let _ = unsafe { take_rc_str(qi_jwt_decode_unverified(ptr::null())) };

    let sec = cstr("super-secret-key-32bytes");
    let max_ttl_tok = unsafe {
        take_rc_str(qi_jwt_sign(
            cstr(r#"{"sub":"u1"}"#).as_ptr(),
            sec.as_ptr(),
            i64::MAX,
        ))
    };
    let ver_ok: serde_json::Value = serde_json::from_str(&unsafe {
        take_rc_str(qi_jwt_verify(cstr(&max_ttl_tok).as_ptr(), sec.as_ptr()))
    })
    .unwrap();
    assert_eq!(ver_ok["有效"], true);

    // alg: none attack
    let alg_none = cstr("eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJzdWIiOiJhZG1pbiJ9.");
    let ver_none: serde_json::Value = serde_json::from_str(&unsafe {
        take_rc_str(qi_jwt_verify(alg_none.as_ptr(), sec.as_ptr()))
    })
    .unwrap();
    assert_eq!(ver_none["有效"], false);

    // Malformed exp string must NOT bypass expiry check
    let bad_exp_tok = unsafe {
        take_rc_str(qi_jwt_sign_alg(
            cstr(r#"{"sub":"u1","exp":"never"}"#).as_ptr(),
            sec.as_ptr(),
            cstr("HS384").as_ptr(),
            0,
        ))
    };
    let ver_bad_exp: serde_json::Value = serde_json::from_str(&unsafe {
        take_rc_str(qi_jwt_verify(cstr(&bad_exp_tok).as_ptr(), sec.as_ptr()))
    })
    .unwrap();
    assert_eq!(ver_bad_exp["有效"], false);

    // Oversized token (> 1 MiB) rejected immediately
    let huge_tok = cstr(&format!(
        "{}.{}.{}",
        "a".repeat(500_000),
        "b".repeat(600_000),
        "c"
    ));
    let ver_huge: serde_json::Value = serde_json::from_str(&unsafe {
        take_rc_str(qi_jwt_verify(huge_tok.as_ptr(), sec.as_ptr()))
    })
    .unwrap();
    assert_eq!(ver_huge["有效"], false);

    // PRNG fuzzing of JWT verification
    let mut rng = XorShift64::new(0x5149_4A57_5400_0004);
    for _ in 0..500 {
        let len = rng.next_usize(200);
        let raw = rng.ascii_bytes(len);
        if let Ok(cs) = CString::new(raw) {
            let out = unsafe { take_rc_str(qi_jwt_verify(cs.as_ptr(), sec.as_ptr())) };
            let v: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
            assert_eq!(v["有效"], false);
        }
    }
}

#[test]
fn stress_weak_refs_multithreaded_with_aba_churn() {
    use std::sync::{Arc, Barrier};

    let mut rng = XorShift64::new(0x5149_5745_414B_0005);
    for _ in 0..64 {
        let sz = 16 + (rng.next_usize(4) * 16) as i64;
        let obj = qi_obj_alloc(sz) as usize;
        let weak = qi_weak_create(obj as *const u8) as usize;
        assert_eq!(qi_weak_is_alive(weak as *const u8), 1);

        let barrier = Arc::new(Barrier::new(6));
        let mut threads = Vec::new();
        for _ in 0..5 {
            let b = barrier.clone();
            qi_weak_retain(weak as *const u8);
            threads.push(std::thread::spawn(move || {
                b.wait();
                for _ in 0..50 {
                    let up = qi_weak_upgrade(weak as *const u8);
                    if !up.is_null() {
                        // Also test creating another weak ref while upgraded strong ref is held
                        let w2 = qi_weak_create(up);
                        qi_weak_release(w2);
                        if qi_obj_dec(up) == 1 {
                            qi_obj_free(up);
                        }
                    }
                    // Allocate & free same-sized objects to churn TLS OBJ_POOL (ABA pressure)
                    let churn = qi_obj_alloc(sz);
                    if qi_obj_dec(churn) == 1 {
                        qi_obj_free(churn);
                    }
                }
                qi_weak_release(weak as *mut u8);
            }));
        }

        barrier.wait();
        if qi_obj_dec(obj as *const u8) == 1 {
            qi_obj_free(obj as *mut u8);
        }
        for t in threads {
            t.join().unwrap();
        }
        assert!(qi_weak_upgrade(weak as *const u8).is_null());
        qi_weak_release(weak as *mut u8);
    }

    // Confirm raw random bytes do not cause issues when stored in strings + weak refs
    let mut buf = [0u8; 64];
    rng.fill_bytes(&mut buf);
    let s = rc_cstr_from_bytes(&buf);
    let ws = qi_weak_create(s as *const u8);
    let up = qi_weak_upgrade(ws);
    assert_eq!(up, s as *mut u8);
    rc_cstr_release(up as *mut c_char);
    rc_cstr_release(s);
    assert!(qi_weak_upgrade(ws).is_null());
    qi_weak_release(ws);
}
