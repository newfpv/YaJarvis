//! Transactional direct provisioning, sharing the saved-network operation and rollback policy.
use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    fn original() -> Snapshot {
        super::super::tests::snap()
    }
    fn request(ssid: &str, security: Security, psk: &str) -> AddRequest {
        AddRequest {ssid:ssid.into(), psk:psk.into(), revision:original().revision(), security, hidden:false}
    }
    #[test]
    fn new_network_requires_explicit_consistent_security_and_unique_profile() {
        let s=original();
        assert!(prepare_add(&s,&request("Дом",Security::Open,"")).is_err());
        assert!(prepare_add(&s,&request("Новая",Security::Open,"password")).is_err());
        assert!(prepare_add(&s,&request("Новая",Security::WpaPsk,"")).is_err());
        assert!(prepare_add(&s,&request("Новая",Security::WpaPsk,"bad\npass")).is_err());
        assert!(prepare_add(&s,&request("Новая",Security::WpaPsk,"safe passphrase")).is_ok());
        assert!(prepare_add(&s,&request("Новая",Security::Open,"")).is_ok());
    }
}
