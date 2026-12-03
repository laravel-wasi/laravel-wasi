use super::*;

// From PHP 8.2's `password_hash` at cost 4, and its `crypt`, which gives `$2b$` and `$2a$` the same hash...
const PHP_2Y: &str = "$2y$04$a00sXhTyLarJluVqJv6oIe39zZcRUDrmRAo3aeIuOn4SVlee0IjP2";
const PHP_2B: &str = "$2b$04$abcdefghijklmnopqrstuuq8DwlpszTVmH1ckl/VPV38Vwtq3col2";
const PHP_LONG: &str = "$2y$04$3TvZ7w7aj8oYRam51lfLJuIPRKDdK87PweCFSEONM2VjNL9cLDrB.";

#[tokio::test]
async fn hashes_from_php_verify() {
    let php_2a = PHP_2B.replacen("$2b$", "$2a$", 1);

    for hash in [PHP_2Y, PHP_2B, &php_2a] {
        assert!(check("secret-password", hash).await, "{hash}");
        assert!(!check("secret-passwore", hash).await, "{hash}");
    }
}

#[tokio::test]
async fn long_passwords_are_checked_by_their_first_72_bytes() {
    let first_72 = "a".repeat(72);

    assert!(check(&format!("{first_72}TAIL-ONE"), PHP_LONG).await);
    assert!(check(&format!("{first_72}OTHER"), PHP_LONG).await);
    assert!(!check(&"a".repeat(71), PHP_LONG).await);
}

#[tokio::test]
async fn empty_malformed_and_other_hashes_never_match() {
    let truncated = &PHP_2Y[..59];
    let other_algorithm = "$argon2id$v=19$m=65536,t=4,p=1$c29tZXNhbHQ$RdescudvJCsgt3ub+b+dWRWJTmaaJObG";
    let buggy_variant = PHP_2B.replacen("$2b$", "$2x$", 1);
    let bad_cost = PHP_2Y.replacen("$04$", "$99$", 1);

    for hash in [
        "",
        "secret-password",
        truncated,
        other_algorithm,
        &buggy_variant,
        &bad_cost,
    ] {
        assert!(!check("secret-password", hash).await, "{hash} matched");
    }
}
