use serde_json::Value;
use toma_core::{Error, parse_unique_json};

pub(super) fn request(bytes: &[u8]) -> serde_json::Result<Value> {
    parse_unique_json::<false>(bytes)
}

pub(super) fn response(bytes: &[u8]) -> toma_core::Result<Value> {
    parse_unique_json::<true>(bytes).map_err(|_| Error::Protocol)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_response_support_does_not_widen_requests() {
        for raw in ["null", "[]", "1.5", "-2", r#"{"_meta":{"extra":[]}}"#] {
            assert!(request(raw.as_bytes()).is_err());
            assert!(response(raw.as_bytes()).is_ok());
        }
        let valid = br#"{"_meta":{"extra":true},"id":18446744073709551615}"#;
        assert_eq!(request(valid).unwrap(), response(valid).unwrap());
    }
}
