use super::Address;
use crate::Result;

/// Fails unless the address is a valid email address with a display name that fits on one header line.
pub(super) fn check(address: &Address, role: &str) -> Result<()> {
    if !crate::validation::valid_email(address.email()) {
        return Err(crate::error::fail(format!(
            "the {role} address `{}` isn't a valid email address",
            address.email().escape_debug()
        )));
    }
    if let Some(name) = address.name() {
        super::check_line(name, &format!("the {role} display name"))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_reject_invalid_addresses_and_header_injection() {
        assert!(check(&Address::new("taylor@laravel.com"), "recipient").is_ok());
        assert!(check(&Address::new("not an address"), "recipient").is_err());
        assert!(check(&Address::new("a@example.com\r\nBcc: b@example.com"), "recipient").is_err());
        assert!(
            check(
                &Address::new("a@example.com").with_name("Taylor\r\nBcc: b@example.com"),
                "recipient"
            )
            .is_err()
        );
    }
}
