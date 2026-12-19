//! サーバー証明書の取り出し。既定の検証は WebKit に任せ、ここでは検証を緩めない。

use std::ffi::c_void;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSData, NSURLCredential, NSURLProtectionSpace};

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecTrustCopyCertificateChain(trust: *mut c_void) -> *mut NSArray<AnyObject>;
    fn SecCertificateCopyData(cert: *const AnyObject) -> *mut NSData;
}

/// サーバー証明書 (末端) の DER。
pub fn leaf_certificate(space: &NSURLProtectionSpace) -> Option<Vec<u8>> {
    unsafe {
        let trust: *mut c_void = msg_send![space, serverTrust];
        if trust.is_null() {
            return None;
        }
        // Copy で始まる関数の戻り値は +1 なので、Retained が所有して解放する
        let chain = Retained::from_raw(SecTrustCopyCertificateChain(trust))?;
        let leaf = chain.firstObject()?;
        let data = Retained::from_raw(SecCertificateCopyData(&*leaf))?;
        Some(data.to_vec())
    }
}

/// この接続のサーバー証明書をそのまま信頼する資格情報。
pub fn credential(space: &NSURLProtectionSpace) -> Option<Retained<NSURLCredential>> {
    unsafe {
        let trust: *mut c_void = msg_send![space, serverTrust];
        if trust.is_null() {
            return None;
        }
        msg_send![objc2::class!(NSURLCredential), credentialForTrust: trust]
    }
}
