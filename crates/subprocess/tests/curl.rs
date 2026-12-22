//! 和系统的 curl 打交道的约定：认查不到吊销状态的报错，写配置文件里带引号的值。

use runode_subprocess::{curl_config_quoted, revocation_unchecked};

#[test]
fn schannel_revocation_failures_are_recognized() {
    let err = "curl exit code: 35: schannel: next InitializeSecurityContext failed: Unknown error \
               (0x80092012) - The revocation function was unable to check revocation for the certificate.";
    assert!(revocation_unchecked(err));
    assert!(revocation_unchecked("schannel: ... (0x80092013) - The revocation server was offline"));
    assert!(!revocation_unchecked("curl exit status: 22: The requested URL returned error: 404"));
}

#[test]
fn config_values_are_quoted() {
    assert_eq!(curl_config_quoted(r#"Authorization: Bearer a"b\c"#), r#""Authorization: Bearer a\"b\\c""#);
    assert_eq!(curl_config_quoted("a\nb\rc\td\u{b}e"), r#""a\nb\rc\td\ve""#);
}
