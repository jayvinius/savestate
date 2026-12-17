use vcs_core::*;
#[test]
fn canonical() {
    let v = Value::Map(vec![(24.into(), Value::Null), (0.into(), (-25).into())]);
    let bytes = encode(v).unwrap();
    assert_eq!(bytes, [0xa2, 0, 0x38, 24, 0x18, 24, 0xf6]);
    validate(&bytes).unwrap();
    for bad in [
        &[0x18, 1][..],
        &[0xa2, 0, 1, 0, 2],
        &[0xa2, 1, 0, 0, 0],
        &[0x9f, 0xff],
        &[0, 0],
        &[0xf9, 0, 0],
        &[0xc0, 1],
        &[0x91; 100],
    ] {
        assert!(validate(bad).is_err(), "{bad:?}");
    }
    assert_ne!(
        hash_domain(domain::TREE, &bytes),
        hash_domain(domain::COMMIT, &bytes)
    );
}
#[test]
fn paths() {
    assert_eq!(canonical_path("Straße/E\u{301}").unwrap(), "strasse/é");
    for p in ["", "../x", "a/./b", "a//b", "/x", "C:/x", "a\\b", "a\0"] {
        assert!(canonical_path(p).is_err())
    }
}
