//! 加密模块 FFI 接口
//!
//! 为 Qi 语言提供 C 接口的加密函数

use super::crypto::{CryptoModule, CryptoOp};
use super::StdlibValue;
use sha2::{Digest, Sha256};
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::OnceLock;

// 全局加密模块实例
static GLOBAL_CRYPTO_MODULE: OnceLock<CryptoModule> = OnceLock::new();

fn get_crypto_module() -> &'static CryptoModule {
    GLOBAL_CRYPTO_MODULE.get_or_init(CryptoModule::new)
}

/// 初始化加密模块
#[no_mangle]
pub extern "C" fn qi_crypto_init() {
    let _ = get_crypto_module();
}

/// MD5 哈希
#[no_mangle]
pub extern "C" fn qi_crypto_md5(input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let input_str = CStr::from_ptr(input).to_string_lossy().to_string();
        let params = vec![StdlibValue::String(input_str)];

        let module = get_crypto_module();
        match module.execute_op(CryptoOp::Md5Hash, &params) {
            Ok(StdlibValue::String(result)) => crate::stdlib::qi_str::rc_cstr_from_string(result),
            _ => std::ptr::null_mut(),
        }
    }
}

/// SHA256 哈希
#[no_mangle]
pub extern "C" fn qi_crypto_sha256(input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let input_str = CStr::from_ptr(input).to_string_lossy().to_string();
        let params = vec![StdlibValue::String(input_str)];

        let module = get_crypto_module();
        match module.execute_op(CryptoOp::Sha256Hash, &params) {
            Ok(StdlibValue::String(result)) => crate::stdlib::qi_str::rc_cstr_from_string(result),
            _ => std::ptr::null_mut(),
        }
    }
}

/// 对字节切片句柄算 SHA256（二进制安全，不经 C 字符串）；句柄无效返回空串
#[no_mangle]
pub extern "C" fn qi_crypto_sha256_bytes(handle: i64) -> *mut c_char {
    // 0 是「没读到」的句柄，别把它算成空内容的摘要
    if handle == 0 {
        return crate::stdlib::qi_str::rc_cstr_from_string(String::new());
    }
    let digest = super::bytes_ffi::with_bytes(handle, |b| {
        Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>()
    });
    crate::stdlib::qi_str::rc_cstr_from_string(digest.unwrap_or_default())
}

/// SHA512 哈希
#[no_mangle]
pub extern "C" fn qi_crypto_sha512(input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let input_str = CStr::from_ptr(input).to_string_lossy().to_string();
        let params = vec![StdlibValue::String(input_str)];

        let module = get_crypto_module();
        match module.execute_op(CryptoOp::Sha512Hash, &params) {
            Ok(StdlibValue::String(result)) => crate::stdlib::qi_str::rc_cstr_from_string(result),
            _ => std::ptr::null_mut(),
        }
    }
}

/// Base64 编码
#[no_mangle]
pub extern "C" fn qi_crypto_base64_encode(input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let input_str = CStr::from_ptr(input).to_string_lossy().to_string();
        let params = vec![StdlibValue::String(input_str)];

        let module = get_crypto_module();
        match module.execute_op(CryptoOp::Base64Encode, &params) {
            Ok(StdlibValue::String(result)) => crate::stdlib::qi_str::rc_cstr_from_string(result),
            _ => std::ptr::null_mut(),
        }
    }
}

/// Base64 解码
#[no_mangle]
pub extern "C" fn qi_crypto_base64_decode(input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let input_str = CStr::from_ptr(input).to_string_lossy().to_string();
        let params = vec![StdlibValue::String(input_str)];

        let module = get_crypto_module();
        match module.execute_op(CryptoOp::Base64Decode, &params) {
            Ok(StdlibValue::String(result)) => crate::stdlib::qi_str::rc_cstr_from_string(result),
            _ => std::ptr::null_mut(),
        }
    }
}

/// HMAC-SHA256
#[no_mangle]
pub extern "C" fn qi_crypto_hmac_sha256(message: *const c_char, key: *const c_char) -> *mut c_char {
    if message.is_null() || key.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let msg = CStr::from_ptr(message).to_string_lossy().to_string();
        let secret_key = CStr::from_ptr(key).to_string_lossy().to_string();
        let params = vec![StdlibValue::String(msg), StdlibValue::String(secret_key)];

        let module = get_crypto_module();
        match module.execute_op(CryptoOp::HMAC_SHA256, &params) {
            Ok(StdlibValue::String(result)) => crate::stdlib::qi_str::rc_cstr_from_string(result),
            _ => std::ptr::null_mut(),
        }
    }
}

/// HMAC-SHA384
#[no_mangle]
pub extern "C" fn qi_crypto_hmac_sha384(message: *const c_char, key: *const c_char) -> *mut c_char {
    if message.is_null() || key.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let msg = CStr::from_ptr(message).to_string_lossy().to_string();
        let secret_key = CStr::from_ptr(key).to_string_lossy().to_string();
        let params = vec![StdlibValue::String(msg), StdlibValue::String(secret_key)];

        let module = get_crypto_module();
        match module.execute_op(CryptoOp::HMAC_SHA384, &params) {
            Ok(StdlibValue::String(result)) => crate::stdlib::qi_str::rc_cstr_from_string(result),
            _ => std::ptr::null_mut(),
        }
    }
}

/// HMAC-SHA512
#[no_mangle]
pub extern "C" fn qi_crypto_hmac_sha512(message: *const c_char, key: *const c_char) -> *mut c_char {
    if message.is_null() || key.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let msg = CStr::from_ptr(message).to_string_lossy().to_string();
        let secret_key = CStr::from_ptr(key).to_string_lossy().to_string();
        let params = vec![StdlibValue::String(msg), StdlibValue::String(secret_key)];

        let module = get_crypto_module();
        match module.execute_op(CryptoOp::HMAC_SHA512, &params) {
            Ok(StdlibValue::String(result)) => crate::stdlib::qi_str::rc_cstr_from_string(result),
            _ => std::ptr::null_mut(),
        }
    }
}

/// 释放字符串内存（委托 rc_cstr_release：非 RC 指针一次性警告后静默泄漏，不崩溃）
#[no_mangle]
pub extern "C" fn qi_crypto_free_string(s: *mut c_char) {
    crate::stdlib::qi_str::rc_cstr_release(s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn test_md5_ffi() {
        let input = CString::new("hello").unwrap();
        let result = qi_crypto_md5(input.as_ptr());

        assert!(!result.is_null());

        let result_str = unsafe { CStr::from_ptr(result).to_string_lossy() };
        assert_eq!(result_str, "5d41402abc4b2a76b9719d911017c592");

        qi_crypto_free_string(result);
    }

    #[test]
    fn sha256_bytes_hashes_past_nul() {
        use crate::stdlib::bytes_ffi::{qi_bytes_create, qi_bytes_push};
        let hash = |bytes: &[u8]| {
            let h = qi_bytes_create();
            for b in bytes {
                qi_bytes_push(h, *b as i64);
            }
            let p = qi_crypto_sha256_bytes(h);
            let s = unsafe { CStr::from_ptr(p).to_string_lossy().into_owned() };
            qi_crypto_free_string(p);
            s
        };
        assert_eq!(
            hash(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash(&[0]),
            "6e340b9cffb37a989ca544e6bb780a2c78901d3fb33738768511a30617afa01d"
        );
        assert_ne!(hash(&[0, 1]), hash(&[0, 2]));
        let p = qi_crypto_sha256_bytes(0);
        assert_eq!(unsafe { CStr::from_ptr(p) }.to_bytes(), b"");
        qi_crypto_free_string(p);
    }

    #[test]
    fn test_sha256_ffi() {
        let input = CString::new("hello").unwrap();
        let result = qi_crypto_sha256(input.as_ptr());

        assert!(!result.is_null());

        let result_str = unsafe { CStr::from_ptr(result).to_string_lossy() };
        assert_eq!(
            result_str,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );

        qi_crypto_free_string(result);
    }

    #[test]
    fn test_base64_ffi() {
        let input = CString::new("hello world").unwrap();
        let encoded = qi_crypto_base64_encode(input.as_ptr());

        assert!(!encoded.is_null());

        let encoded_str = unsafe { CStr::from_ptr(encoded).to_string_lossy().to_string() };
        assert_eq!(encoded_str, "aGVsbG8gd29ybGQ=");

        let decoded = qi_crypto_base64_decode(encoded);
        let decoded_str = unsafe { CStr::from_ptr(decoded).to_string_lossy() };
        assert_eq!(decoded_str, "hello world");

        qi_crypto_free_string(encoded);
        qi_crypto_free_string(decoded);
    }
}
