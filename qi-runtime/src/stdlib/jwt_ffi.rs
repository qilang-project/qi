//! 标准库.JWT —— HS256 / HS384 / HS512 JWT 签发、验签（含 `exp`/`nbf` 校验）与无验签解码。

#![allow(non_snake_case)]

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Sha256, Sha384, Sha512};
use std::ffi::CStr;
use std::os::raw::c_char;
use std::time::{SystemTime, UNIX_EPOCH};

use super::qi_str::rc_cstr_from_string;

fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn sign_bytes(alg: &str, secret: &[u8], signing_input: &[u8]) -> Option<Vec<u8>> {
    match alg {
        "HS256" => {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret).ok()?;
            mac.update(signing_input);
            Some(mac.finalize().into_bytes().to_vec())
        }
        "HS384" => {
            let mut mac = Hmac::<Sha384>::new_from_slice(secret).ok()?;
            mac.update(signing_input);
            Some(mac.finalize().into_bytes().to_vec())
        }
        "HS512" => {
            let mut mac = Hmac::<Sha512>::new_from_slice(secret).ok()?;
            mac.update(signing_input);
            Some(mac.finalize().into_bytes().to_vec())
        }
        _ => None,
    }
}

const MAX_JWT_TOKEN_BYTES: usize = 1024 * 1024;

pub fn jwt_sign_impl(payload_json: &str, secret: &str, alg: &str, ttl_secs: i64) -> String {
    let alg = match alg.to_ascii_uppercase().as_str() {
        "HS384" => "HS384",
        "HS512" => "HS512",
        _ => "HS256",
    };
    let mut claims: serde_json::Map<String, serde_json::Value> =
        match serde_json::from_str::<serde_json::Value>(payload_json) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
    let now = now_epoch_secs();
    claims
        .entry("iat".to_string())
        .or_insert_with(|| now.into());
    if ttl_secs > 0 && !claims.contains_key("exp") {
        claims.insert("exp".to_string(), now.saturating_add(ttl_secs).into());
    }
    let header_json = serde_json::json!({ "alg": alg, "typ": "JWT" }).to_string();
    let payload_str = serde_json::Value::Object(claims).to_string();
    let h_b64 = URL_SAFE_NO_PAD.encode(header_json.as_bytes());
    let p_b64 = URL_SAFE_NO_PAD.encode(payload_str.as_bytes());
    let signing_input = format!("{}.{}", h_b64, p_b64);
    let Some(sig) = sign_bytes(alg, secret.as_bytes(), signing_input.as_bytes()) else {
        return String::new();
    };
    let s_b64 = URL_SAFE_NO_PAD.encode(sig);
    format!("{}.{}", signing_input, s_b64)
}

pub fn jwt_verify_impl(token: &str, secret: &str) -> serde_json::Value {
    let fail = |msg: &str| {
        serde_json::json!({
            "有效": false,
            "载荷": serde_json::Value::Null,
            "错误": msg,
        })
    };
    let trimmed = token.trim();
    if trimmed.len() > MAX_JWT_TOKEN_BYTES {
        return fail("JWT 长度超过上限");
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() != 3 {
        return fail("JWT 格式无效（应为三段式）");
    }
    let Ok(header_bytes) = URL_SAFE_NO_PAD.decode(parts[0]) else {
        return fail("JWT 头部 Base64URL 解码失败");
    };
    let Ok(header) = serde_json::from_slice::<serde_json::Value>(&header_bytes) else {
        return fail("JWT 头部不是合法 JSON");
    };
    let alg = header["alg"].as_str().unwrap_or("");
    let Ok(sig_bytes) = URL_SAFE_NO_PAD.decode(parts[2]) else {
        return fail("JWT 签名解码失败");
    };
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let Some(expected) = sign_bytes(alg, secret.as_bytes(), signing_input.as_bytes()) else {
        return fail(&format!("不支持的签名算法: {}", alg));
    };
    if !super::crypto_ffi::constant_time_bytes_eq(&sig_bytes, &expected) {
        return fail("JWT 签名校验失败");
    }
    let Ok(payload_bytes) = URL_SAFE_NO_PAD.decode(parts[1]) else {
        return fail("JWT 载荷解码失败");
    };
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&payload_bytes) else {
        return fail("JWT 载荷不是合法 JSON");
    };
    let now = now_epoch_secs();
    if let Some(exp_val) = payload.get("exp") {
        let Some(exp) = exp_val.as_i64() else {
            return fail("JWT exp 字段类型无效");
        };
        if now >= exp {
            return fail("JWT 已过期");
        }
    }
    if let Some(nbf_val) = payload.get("nbf") {
        let Some(nbf) = nbf_val.as_i64() else {
            return fail("JWT nbf 字段类型无效");
        };
        if now < nbf {
            return fail("JWT 尚未生效");
        }
    }
    serde_json::json!({
        "有效": true,
        "载荷": payload,
        "错误": "",
    })
}

/// 签发 HS256 JWT（过期秒 <= 0 表示不自动写 `exp`）。
#[no_mangle]
pub extern "C" fn qi_jwt_sign(
    payload_json: *const c_char,
    secret: *const c_char,
    ttl_secs: i64,
) -> *mut c_char {
    rc_cstr_from_string(jwt_sign_impl(
        cstr_to_str(payload_json),
        cstr_to_str(secret),
        "HS256",
        ttl_secs,
    ))
}

/// 按指定算法（HS256 / HS384 / HS512）签发 JWT。
#[no_mangle]
pub extern "C" fn qi_jwt_sign_alg(
    payload_json: *const c_char,
    secret: *const c_char,
    alg: *const c_char,
    ttl_secs: i64,
) -> *mut c_char {
    rc_cstr_from_string(jwt_sign_impl(
        cstr_to_str(payload_json),
        cstr_to_str(secret),
        cstr_to_str(alg),
        ttl_secs,
    ))
}

/// 验证 JWT 签名与过期时间，返回 JSON：`{"有效":true,"载荷":{...},"错误":""}`。
#[no_mangle]
pub extern "C" fn qi_jwt_verify(token: *const c_char, secret: *const c_char) -> *mut c_char {
    rc_cstr_from_string(jwt_verify_impl(cstr_to_str(token), cstr_to_str(secret)).to_string())
}

/// 不验签仅解码 JWT 头部与载荷，返回 `{"头部":{...},"载荷":{...}}`。
#[no_mangle]
pub extern "C" fn qi_jwt_decode_unverified(token: *const c_char) -> *mut c_char {
    let trimmed = cstr_to_str(token).trim();
    if trimmed.len() > MAX_JWT_TOKEN_BYTES {
        return rc_cstr_from_string(r#"{"头部":null,"载荷":null}"#.to_string());
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() < 2 {
        return rc_cstr_from_string(r#"{"头部":null,"载荷":null}"#.to_string());
    }
    let h = URL_SAFE_NO_PAD
        .decode(parts[0])
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .unwrap_or(serde_json::Value::Null);
    let p = URL_SAFE_NO_PAD
        .decode(parts[1])
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .unwrap_or(serde_json::Value::Null);
    rc_cstr_from_string(serde_json::json!({ "头部": h, "载荷": p }).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_sign_and_verify() {
        let tok = jwt_sign_impl(r#"{"uid":42,"role":"admin"}"#, "top-secret", "HS256", 3600);
        let ok = jwt_verify_impl(&tok, "top-secret");
        assert_eq!(ok["有效"], true);
        assert_eq!(ok["载荷"]["uid"], 42);

        let bad = jwt_verify_impl(&tok, "wrong-secret");
        assert_eq!(bad["有效"], false);
    }
}
