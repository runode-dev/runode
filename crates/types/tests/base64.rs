//! 标准 base64 的编码。

use runode_types::base64::{encode, encode_into};

#[test]
fn pads_like_the_standard() {
    for (data, encoded) in [
        (&b""[..], ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"foobar", "Zm9vYmFy"),
        (b"\xfb\xef\xbe\xff\xff\xff", "++++////"),
    ] {
        assert_eq!(encode(data), encoded);
    }
}

#[test]
fn encoding_into_a_buffer_appends() {
    let mut out = b"data:".to_vec();
    encode_into(b"foo", &mut out);
    assert_eq!(out, b"data:Zm9v");
}
