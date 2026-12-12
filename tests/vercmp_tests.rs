use std::cmp::Ordering;

use archupgrade::alpm_db::{matches_version_op, vercmp};
use archupgrade::spec::schema::VersionOp;

fn assert_vercmp(a: &str, b: &str, expected: Ordering) {
    assert_eq!(vercmp(a, b), expected, "vercmp({a:?}, {b:?})");
    assert_eq!(vercmp(b, a), expected.reverse(), "vercmp({b:?}, {a:?})");
}

#[test]
fn pacman_vercmptest_basic_and_equality_vectors() {
    let cases = [
        ("1.0.0", "1.0.0", Ordering::Equal),
        ("1.0.0-1", "1.0.0-1", Ordering::Equal),
        ("1.0.0", "1.0.1", Ordering::Less),
        ("1.0.0-1", "1.0.0-2", Ordering::Less),
        ("1.0.0-1", "1.0.1-1", Ordering::Less),
        ("1.0.0-2", "1.0.1-1", Ordering::Less),
        ("1.0", "1.0.0", Ordering::Less),
        ("1.0", "1.0.1", Ordering::Less),
        ("1.0.0", "1.0.0.1", Ordering::Less),
        ("1.0.10", "1.0.2", Ordering::Greater),
        ("1.00.1", "1.0.1", Ordering::Equal),
        ("1.001", "1.1", Ordering::Equal),
        ("1.01", "1.1", Ordering::Equal),
        ("1.0-1", "1.0", Ordering::Equal),
        ("1.0-2", "1.0", Ordering::Equal),
        ("1.0.", "1.0", Ordering::Greater),
        ("1.0.", "1.0_", Ordering::Equal),
    ];
    for (a, b, expected) in cases {
        assert_vercmp(a, b, expected);
    }
}

#[test]
fn pacman_vercmptest_prerelease_and_alpha_numeric_vectors() {
    let cases = [
        ("1.0a", "1.0b", Ordering::Less),
        ("1.0b", "1.0beta", Ordering::Less),
        ("1.0beta", "1.0p", Ordering::Less),
        ("1.0p", "1.0pre", Ordering::Less),
        ("1.0pre", "1.0rc", Ordering::Less),
        ("1.0rc", "1.0", Ordering::Less),
        ("1.0", "1.0.a", Ordering::Less),
        ("1.0.a", "1.0.1", Ordering::Less),
        ("1.0a", "1.0.a", Ordering::Less),
        ("1.0a1", "1.0a2", Ordering::Less),
        ("1.0a", "1.0a1", Ordering::Less),
        ("1.0alpha", "1.0", Ordering::Less),
        ("1.0.alpha", "1.0", Ordering::Greater),
        ("1.0_alpha", "1.0", Ordering::Greater),
        ("1.0", "1..0", Ordering::Less),
        ("1.5.b", "1.5", Ordering::Greater),
        ("1.5b", "1.5", Ordering::Less),
        ("2.0", "2.0a", Ordering::Greater),
        ("2.0a", "2.0.1", Ordering::Less),
        ("1.0-1", "1.0-1.1", Ordering::Less),
        ("1.0-1.1", "1.0-2", Ordering::Less),
        ("1.0-1a", "1.0-1", Ordering::Less),
    ];
    for (a, b, expected) in cases {
        assert_vercmp(a, b, expected);
    }
}

#[test]
fn pacman_vercmptest_epoch_and_real_arch_packages() {
    let cases = [
        ("0:1.0-1", "1.0-1", Ordering::Equal),
        ("1:1.0-1", "2.0-1", Ordering::Greater),
        ("1:1.0-1", "0:99.0-1", Ordering::Greater),
        ("2:1.0-1", "1:9.9-9", Ordering::Greater),
        (":1.0-1", "1.0-1", Ordering::Equal),
        ("6.1.0-3", "6.1.0", Ordering::Equal),
        ("6.1.0-3", "6.1.1-1", Ordering::Less),
        ("6.1.1-1", "6.1.0-3", Ordering::Greater),
        ("7.0.0.r3.g7736133-8", "7.0.0-1", Ordering::Greater),
        ("20250613.12fe085f-5", "20250613.12fe085f-4", Ordering::Greater),
        ("1.8.4-1", "1.9-1", Ordering::Less),
        ("1.9.0-1", "1.9-1", Ordering::Greater),
        ("2.1.0-1", "3.0-1", Ordering::Less),
        ("6.0.5-1", "6.0-1", Ordering::Greater),
        ("5.27.11-1", "6.0.0-1", Ordering::Less),
    ];
    for (a, b, expected) in cases {
        assert_vercmp(a, b, expected);
    }
}

#[test]
fn matches_version_op_handles_all_operators() {
    assert!(matches_version_op("6.1.0-3", VersionOp::Gte, "6.1.0"));
    assert!(matches_version_op("6.1.0-3", VersionOp::Lt, "6.1.1"));
    assert!(!matches_version_op("6.1.1-1", VersionOp::Lt, "6.1.1"));
    assert!(matches_version_op("6.1.1-1", VersionOp::Lte, "6.1.1"));
    assert!(matches_version_op("6.1.1-1", VersionOp::Eq, "6.1.1"));
    assert!(matches_version_op("6.1.1-1", VersionOp::Neq, "6.1.0"));
    assert!(matches_version_op("7.0.0-1", VersionOp::Gt, "6.1.1"));
}
