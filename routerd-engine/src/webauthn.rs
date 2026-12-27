//! Passkeys of approvers: WebAuthn assertions with ES256, which is ECDSA over P-256 with
//! SHA-256.
//!
//! The browser does not sign the statement itself. It signs what the authenticator says
//! about the ceremony, and the hash of a JSON text that has the statement as its challenge:
//!
//! ```text
//! signature over  authenticator_data || SHA-256(client_data)
//! client_data     {"type":"webauthn.get","challenge":C,"origin":"https://…",…}
//! C               base64url without padding of SHA-256(signed_message(statement))
//! ```
//!
//! So a signature alone proves little. The page it was made on, the user who was there and
//! the statement are in the two texts, and every one of them is checked here. The relying
//! party and the origins belong to the key. They are enrolled with it on the device, and no
//! request of Core has them.
//!
//! On the wire `authenticator_data`, `client_data` and the signature in ASN.1 DER are
//! standard base64 with padding, like every other key and signature here.
//!
//! The signature counter is not used: the challenge already makes a signature good for one
//! change, and synced passkeys do not count.

use std::collections::BTreeSet;
use std::fmt;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, ECDH_P256};
use ring::rand::SystemRandom;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
use routerd_protocol::common::{DnsName, Sha256};
use routerd_protocol::transaction::Approval;
use routerd_protocol::{ErrorCode, ProtocolError};
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::Digest;

use crate::canonical::sha256;
use crate::object::Object;

/// A point of P-256 as `0x04`, x and y.
const POINT: usize = 65;
/// Hash of the relying party ID, flags and signature counter. Extensions can follow.
const SHORTEST_DATA: usize = 37;
/// Somebody was there.
const USER_PRESENT: u8 = 0x01;
/// It was the owner of the key, by a PIN or a fingerprint for example.
const USER_VERIFIED: u8 = 0x04;
/// The passkey may be copied to other devices, and it has been.
const BACKUP_ELIGIBLE: u8 = 0x08;
const BACKED_UP: u8 = 0x10;
/// A new public key follows, which is only so at a registration.
const ATTESTED: u8 = 0x40;
/// Extensions follow.
const EXTENSIONS: u8 = 0x80;

fn invalid(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ApprovalInvalid, message)
}

/// The host of a page that a browser would use a passkey on. An IP address is none, also not
/// in a form that only a browser takes for one, such as `192.0.2.1` as `c0.0.2.1.0x1`.
fn is_domain(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or_default();
    let is_digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    let is_hex = |text: &str| text.bytes().all(|b| b.is_ascii_hexdigit());
    let is_number = is_digits(last) || last.strip_prefix("0x").is_some_and(is_hex);
    DnsName::new(name).is_ok() && name.contains('.') && !name.contains('_') && !is_number
}

/// Whether a browser would write an origin like this, and may use the passkeys of `rp_id` on
/// it. It writes no path, no slash at the end and no default port.
fn is_origin(origin: &str, rp_id: &str) -> bool {
    let Some(rest) = origin.strip_prefix("https://") else {
        return false;
    };
    let (host, port) = match rest.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (rest, None),
    };
    let is_own = host == rp_id
        || host
            .strip_suffix(rp_id)
            .is_some_and(|sub| sub.ends_with('.'));
    let is_port = |text: &str| {
        text.parse::<u16>()
            .is_ok_and(|port| port != 0 && port != 443 && port.to_string() == text)
    };
    is_domain(host) && is_own && port.is_none_or(is_port)
}

/// ring looks at a point only when it uses it, and this is the use that says what is wrong.
fn is_on_curve(point: &[u8; POINT]) -> bool {
    let peer = ring::agreement::UnparsedPublicKey::new(&ECDH_P256, point);
    EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new())
        .and_then(|own| agree_ephemeral(own, &peer, |_| ()))
        .is_ok()
}

/// The public key of a passkey, with the pages it may be used on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Object<Enrolled>", into = "Enrolled")]
pub struct Passkey {
    point: [u8; POINT],
    key_id: Sha256,
    rp_id: String,
    origins: BTreeSet<String>,
}

impl Passkey {
    /// `public_key` is the uncompressed point in base64: the last 65 bytes of what
    /// `getPublicKey()` returns in the browser.
    pub fn new(
        public_key: &str,
        rp_id: impl Into<String>,
        origins: Vec<String>,
    ) -> Result<Self, ProtocolError> {
        let point: [u8; POINT] = STANDARD
            .decode(public_key)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| {
                invalid("the public key of a passkey is an uncompressed P-256 point, 65 bytes in base64")
            })?;
        if !is_on_curve(&point) {
            return Err(invalid("this public key is not a point of P-256"));
        }
        let rp_id = rp_id.into();
        if !is_domain(&rp_id) {
            return Err(invalid(
                "the relying party ID has to be a full domain name in lowercase, and no IP address",
            ));
        }
        let count = origins.len();
        let origins = BTreeSet::from_iter(origins);
        if origins.is_empty() || origins.len() < count {
            return Err(invalid("a passkey needs origins, and each one once"));
        }
        if !origins.iter().all(|origin| is_origin(origin, &rp_id)) {
            return Err(invalid(
                "an origin has to be https://NAME or https://NAME:PORT, without a slash at the \
                 end and without port 443, where NAME is the relying party ID or below it",
            ));
        }
        Ok(Self {
            key_id: sha256(&point)?,
            point,
            rp_id,
            origins,
        })
    }

    /// SHA-256 of the 65 bytes of the public key.
    pub fn key_id(&self) -> &Sha256 {
        &self.key_id
    }

    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    pub fn origins(&self) -> impl Iterator<Item = &str> {
        self.origins.iter().map(String::as_str)
    }

    /// Check an assertion for `message`, which routerd has built from its own state.
    pub(crate) fn verify(&self, message: &[u8], approval: &Approval) -> Result<(), ProtocolError> {
        let decode = |text: Option<&str>| {
            text.and_then(|text| STANDARD.decode(text).ok())
                .ok_or_else(|| {
                    invalid("a webauthn approval has its three parts in base64 with padding")
                })
        };
        let data = decode(approval.authenticator_data.as_ref().map(|t| t.as_str()))?;
        let client = decode(approval.client_data.as_ref().map(|t| t.as_str()))?;
        let signature = decode(Some(approval.signature.as_str()))?;

        self.check_client(&client, message)?;
        self.check_authenticator(&data)?;
        let signed = [&data[..], &sha2::Sha256::digest(&client)[..]].concat();
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &self.point)
            .verify(&signed, &signature)
            .map_err(|_| invalid("the signature does not fit this change"))
    }

    /// What the browser says: which page has asked for a signature, and over what.
    fn check_client(&self, client: &[u8], message: &[u8]) -> Result<(), ProtocolError> {
        let Object(client) = serde_json::from_slice::<Object<ClientData>>(client)
            .map_err(|_| invalid("client_data is not the JSON object of a browser"))?;
        if client.kind != "webauthn.get" {
            return Err(invalid("client_data is not about a signature"));
        }
        if client.challenge != URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(message)) {
            return Err(invalid("the passkey was asked about something else"));
        }
        if !self.origins.contains(&client.origin) {
            return Err(invalid("this passkey may not be used on that page"));
        }
        if client.cross_origin || client.has_top_origin {
            return Err(invalid("the page was inside a page of somebody else"));
        }
        Ok(())
    }

    /// What the authenticator says: for whom it has signed, and who was there.
    fn check_authenticator(&self, data: &[u8]) -> Result<(), ProtocolError> {
        if data.len() < SHORTEST_DATA {
            return Err(invalid("authenticator_data is too short"));
        }
        let (rp_id_hash, rest) = data.split_at(32);
        if rp_id_hash != &sha2::Sha256::digest(&self.rp_id)[..] {
            return Err(invalid("the passkey has signed for another relying party"));
        }
        let has = |flags: u8| rest[0] & flags == flags;
        if !has(USER_PRESENT | USER_VERIFIED) {
            return Err(invalid(
                "the passkey has not verified that its owner was there",
            ));
        }
        if has(ATTESTED) {
            return Err(invalid("authenticator_data is from a registration"));
        }
        if has(BACKED_UP) && !has(BACKUP_ELIGIBLE) {
            return Err(invalid(
                "the passkey says that it was copied and that it cannot be",
            ));
        }
        if has(EXTENSIONS) != (data.len() > SHORTEST_DATA) {
            return Err(invalid(
                "the length of authenticator_data does not fit its flags",
            ));
        }
        Ok(())
    }
}

/// The base64 of the public key.
impl fmt::Display for Passkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&STANDARD.encode(self.point))
    }
}

/// A [`Passkey`] in a file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrolled {
    public_key: String,
    rp_id: String,
    origins: Vec<String>,
}

impl TryFrom<Object<Enrolled>> for Passkey {
    type Error = ProtocolError;

    fn try_from(Object(entry): Object<Enrolled>) -> Result<Self, ProtocolError> {
        Self::new(&entry.public_key, entry.rp_id, entry.origins)
    }
}

impl From<Passkey> for Enrolled {
    fn from(key: Passkey) -> Self {
        Self {
            public_key: key.to_string(),
            rp_id: key.rp_id,
            origins: key.origins.into_iter().collect(),
        }
    }
}

/// The part of `CollectedClientData` that matters. A field that is there twice is an error.
/// Other fields are not, because browsers add new ones.
#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    /// Older browsers leave it out.
    #[serde(rename = "crossOrigin", default)]
    cross_origin: bool,
    /// The page around the one that has asked. It is there only if there is one.
    #[serde(rename = "topOrigin", default, deserialize_with = "is_there")]
    has_top_origin: bool,
}

fn is_there<'de, D: Deserializer<'de>>(from: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(from).map(|_| true)
}

#[cfg(test)]
mod tests {
    use routerd_protocol::common::Text;
    use routerd_protocol::transaction::{ApprovalScheme, Signature};
    use serde_json::json;

    use super::*;
    use crate::authenticator::{Assertion, Authenticator, ORIGIN, RP_ID};

    /// The confirm statement of the vectors in [`keys`](crate::keys), as an approver signs it.
    const MESSAGE: &str = "panoptikon-routerd/confirm/v1\0{\"base_generation\":1,\
        \"boot_id\":\"00000000-0000-4000-8000-00000000000b\",\
        \"challenge\":\"0123456789abcdef0123456789abcdef\",\
        \"device_id\":\"00000000-0000-4000-8000-00000000000d\",\
        \"document_digest\":\"1111111111111111111111111111111111111111111111111111111111111111\",\
        \"generation\":2,\
        \"plan_digest\":\"2222222222222222222222222222222222222222222222222222222222222222\",\
        \"purpose\":\"panoptikon-routerd/confirm/v1\",\
        \"store_epoch\":\"00000000-0000-4000-8000-00000000000e\",\
        \"transaction_id\":\"00000000-0000-4000-8000-000000000064\"}";

    // Made with OpenSSL. The signature has the nonce of RFC 6979.
    const PUBLIC: &str = "BMZTFJWEKHSzt1q5rY35E6/wRZortnbjdldhQmIlr4tQp5e9EMhPdHNDMrvW5V4celdX\
                          oLovC7TJL4sksUKc6z0=";
    const KEY_ID: &str = "4d1d88571c3742c87565cfb8775068cdf9921cf3c19a36089efa7def6903401d";
    const CHALLENGE: &str = "G-PYtDqxKHCUEKw6It0ZgDd5PnG_4FxiBDpC1-hjt2E";
    const AUTHENTICATOR_DATA: &str = "Z2yPW4+9hsx1O3ja1rvk5HF1lzn0Df1P9Tu+J78Bc54FAAAABw==";
    const CLIENT_DATA: &str = "eyJ0eXBlIjoid2ViYXV0aG4uZ2V0IiwiY2hhbGxlbmdlIjoiRy1QWXREcXhLSENV\
        RUt3Nkl0MFpnRGQ1UG5HXzRGeGlCRHBDMS1oanQyRSIsIm9yaWdpbiI6Imh0dHBzOi8vZ2F0ZXdheS5leGFtcGxl\
        LnRlc3QiLCJjcm9zc09yaWdpbiI6ZmFsc2V9";
    const SIGNATURE: &str = "MEYCIQDamk+rlSLNBpNf2rFJfJ40GoGD2MqUxi0lsMkwQEKOCQIhAJOshslwXZWP\
                             +56+mbnkcD9I9vSLCfgU5ABywhlf9daE";

    fn passkey() -> Passkey {
        Passkey::new(PUBLIC, RP_ID, vec![ORIGIN.to_owned()]).unwrap()
    }

    fn vector() -> Approval {
        Approval {
            key_id: Sha256::new(KEY_ID).unwrap(),
            scheme: ApprovalScheme::Webauthn,
            signature: Signature::new(SIGNATURE).unwrap(),
            authenticator_data: Some(Text::new(AUTHENTICATOR_DATA).unwrap()),
            client_data: Some(Text::new(CLIENT_DATA).unwrap()),
        }
    }

    fn check(approval: &Approval) -> Result<(), String> {
        passkey()
            .verify(MESSAGE.as_bytes(), approval)
            .map_err(|error| {
                assert_eq!(error.code, ErrorCode::ApprovalInvalid);
                error.message
            })
    }

    fn assert_refused(approval: &Approval, reason: &str) {
        let error = check(approval).expect_err(reason);
        assert!(error.contains(reason), "{error}, not {reason}");
    }

    #[test]
    fn the_vector_is_accepted_and_nothing_else_of_its_kind() {
        assert_eq!(passkey().to_string(), PUBLIC);
        assert_eq!(passkey().key_id().as_str(), KEY_ID);
        let client = STANDARD.decode(CLIENT_DATA).unwrap();
        let client: serde_json::Value = serde_json::from_slice(&client).unwrap();
        assert_eq!(client["challenge"], CHALLENGE);
        check(&vector()).unwrap();

        let other = passkey().verify(b"something else", &vector()).unwrap_err();
        assert!(other.message.contains("something else"));
        let text = |bytes: &[u8]| STANDARD.encode(bytes);
        // Every single byte is under the signature.
        let data = STANDARD.decode(AUTHENTICATOR_DATA).unwrap();
        for i in 0..data.len() {
            let mut data = data.clone();
            data[i] ^= 0x40;
            let mut tampered = vector();
            tampered.authenticator_data = Some(Text::new(text(&data)).unwrap());
            assert!(check(&tampered).is_err(), "byte {i}");
        }
        // This one still says the same, for a parser.
        let client = STANDARD.decode(CLIENT_DATA).unwrap();
        let mut tampered = vector();
        tampered.client_data = Some(Text::new(text(&[&client[..], b" "].concat())).unwrap());
        assert_refused(&tampered, "does not fit");

        let signature = STANDARD.decode(SIGNATURE).unwrap();
        for i in 0..signature.len() {
            let mut signature = signature.clone();
            signature[i] ^= 1;
            let mut tampered = vector();
            tampered.signature = Signature::new(text(&signature)).unwrap();
            assert_refused(&tampered, "does not fit");
        }
        let mut longer = vector();
        longer.signature = Signature::new(text(&[&signature[..], &[0]].concat())).unwrap();
        assert_refused(&longer, "does not fit");
    }

    /// The key signs all of these, so only the check itself can refuse them.
    #[test]
    fn a_good_signature_over_a_bad_assertion_is_refused() {
        let key = Authenticator::first();
        assert_eq!(key.public_key(), PUBLIC);
        let good = Assertion::new(MESSAGE.as_bytes());
        check(&key.sign(&good)).unwrap();

        type Edit = fn(&mut Assertion);
        let client: [(&str, Edit); 19] = [
            ("not about a signature", |a| {
                a.client["type"] = json!("webauthn.create");
            }),
            ("something else", |a| a.client["challenge"] = json!("")),
            ("something else", |a| {
                // The same bytes with padding, and in the other alphabet.
                let challenge = a.client["challenge"].as_str().unwrap();
                a.client["challenge"] = json!(format!("{challenge}="));
            }),
            ("something else", |a| {
                let challenge = a.client["challenge"].as_str().unwrap();
                a.client["challenge"] = json!(challenge.replace('-', "+").replace('_', "/"));
            }),
            ("that page", |a| {
                a.client["origin"] = json!("http://gateway.example.test");
            }),
            ("that page", |a| {
                a.client["origin"] = json!("https://gateway.example.test/");
            }),
            ("that page", |a| {
                a.client["origin"] = json!("https://gateway.example.test:8443");
            }),
            ("that page", |a| {
                a.client["origin"] = json!("https://gateway.example.test.evil.test");
            }),
            ("that page", |a| {
                a.client["origin"] = json!("https://evil.gateway.example.test");
            }),
            ("that page", |a| {
                a.client["origin"] = json!("https://192.0.2.1");
            }),
            ("that page", |a| {
                a.client["origin"] = json!("https://GATEWAY.example.test");
            }),
            ("somebody else", |a| a.client["crossOrigin"] = json!(true)),
            ("somebody else", |a| {
                a.client["topOrigin"] = json!("https://evil.test");
            }),
            ("somebody else", |a| a.client["topOrigin"] = json!(null)),
            ("not the JSON object", |a| {
                a.client["crossOrigin"] = json!("false");
            }),
            ("not the JSON object", |a| {
                a.client["crossOrigin"] = json!(null);
            }),
            ("not the JSON object", |a| {
                a.client.as_object_mut().unwrap().remove("origin");
            }),
            ("not the JSON object", |a| {
                a.client.as_object_mut().unwrap().remove("type");
            }),
            ("not the JSON object", |a| {
                let fields = ["type", "challenge", "origin"].map(|name| a.client[name].clone());
                a.client = json!(fields);
            }),
        ];
        let data: [(&str, Edit); 12] = [
            ("another relying party", |a| a.set_rp_id("example.test")),
            ("another relying party", |a| a.set_rp_id("192.0.2.1")),
            ("owner was there", |a| a.set_flags(0)),
            ("owner was there", |a| a.set_flags(USER_VERIFIED)),
            // Without a PIN or a fingerprint, also with every other flag.
            ("owner was there", |a| a.set_flags(!USER_VERIFIED)),
            ("too short", |a| a.data.truncate(36)),
            ("from a registration", |a| a.set_flags(0x45)),
            ("from a registration", |a| {
                a.set_flags(0xc5);
                a.data.push(0xa0);
            }),
            ("that it cannot be", |a| a.set_flags(0x15)),
            ("does not fit its flags", |a| a.set_flags(0x85)),
            ("does not fit its flags", |a| a.data.push(0xa0)),
            ("does not fit its flags", |a| {
                a.set_flags(0x1d);
                a.data.push(0xa0);
            }),
        ];
        for (reason, edit) in client.into_iter().chain(data) {
            let mut bad = good.clone();
            edit(&mut bad);
            assert_refused(&key.sign(&bad), reason);
        }

        // The same field twice, where a lenient parser takes the last one.
        let text = good.client.to_string();
        let twice = text.replacen('{', "{\"origin\":\"https://evil.test\",", 1);
        for bad in [twice, format!("{text}{text}"), String::new()] {
            let approval = key.sign_text(&good.data, bad.as_bytes());
            assert_refused(&approval, "not the JSON object");
        }

        // What a browser may do differently.
        let fine: [Edit; 5] = [
            |a| a.client["other_keys_can_be_added_here"] = json!("do not compare"),
            |a| {
                a.client.as_object_mut().unwrap().remove("crossOrigin");
            },
            // A synced passkey, and one that could be.
            |a| a.set_flags(0x1d),
            |a| a.set_flags(0x0d),
            // Extensions.
            |a| {
                a.set_flags(0x85);
                a.data.push(0xa0);
            },
        ];
        for edit in fine {
            let mut other = good.clone();
            edit(&mut other);
            check(&key.sign(&other)).unwrap();
        }
    }

    #[test]
    fn another_key_and_other_spellings_are_refused() {
        let good = Assertion::new(MESSAGE.as_bytes());
        let mut stranger = Authenticator::second().sign(&good);
        assert_refused(&stranger, "does not fit");
        stranger.key_id = Sha256::new(KEY_ID).unwrap();
        assert_refused(&stranger, "does not fit");

        let der = STANDARD.decode(SIGNATURE).unwrap();
        // r and s alone, as WebCrypto has them. Both begin with a zero byte in the DER.
        let raw = [&der[5..37], &der[40..72]].concat();
        let url_safe = SIGNATURE.replace('+', "-").replace('/', "_");
        for text in [STANDARD.encode(raw), url_safe, "x".to_owned()] {
            let mut bad = vector();
            bad.signature = Signature::new(text).unwrap();
            assert!(check(&bad).is_err());
        }
        for text in [
            None,
            Some(""),
            Some("x"),
            Some(AUTHENTICATOR_DATA.trim_end_matches('=')),
        ] {
            let mut bad = vector();
            bad.authenticator_data = text.map(|text| Text::new(text).unwrap());
            assert!(check(&bad).is_err(), "{text:?}");
        }
        for text in [None, Some(""), Some("{}")] {
            let mut bad = vector();
            bad.client_data = text.map(|text| Text::new(text).unwrap());
            assert!(check(&bad).is_err(), "{text:?}");
        }
    }

    #[test]
    fn only_pages_with_a_name_and_https_can_be_enrolled() {
        let enroll = |rp_id: &str, origins: &[&str]| {
            let origins = origins.iter().map(|origin| (*origin).to_owned()).collect();
            Passkey::new(PUBLIC, rp_id, origins).map(drop)
        };
        for good in [
            &["https://gateway.example.test"][..],
            &["https://ui.gateway.example.test"],
            &[
                "https://gateway.example.test:8443",
                "https://gateway.example.test",
            ],
        ] {
            enroll(RP_ID, good).unwrap();
        }
        for origin in [
            "",
            "gateway.example.test",
            "http://gateway.example.test",
            "HTTPS://gateway.example.test",
            "https://",
            "https://gateway.example.test/",
            "https://gateway.example.test/ui",
            "https://gateway.example.test?x",
            "https://gateway.example.test#x",
            "https://gateway.example.test.",
            "https://gateway.example.test:",
            "https://gateway.example.test:0",
            "https://gateway.example.test:443",
            "https://gateway.example.test:08443",
            "https://gateway.example.test:+8443",
            "https://gateway.example.test:65536",
            "https://gateway.example.test:8443/",
            "https://user@gateway.example.test",
            "https://Gateway.example.test",
            "https://*.gateway.example.test",
            "https://example.test",
            "https://evilgateway.example.test",
            "https://gateway.example.test.evil.test",
            "https://192.0.2.1",
            "https://[2001:db8::1]",
            " https://gateway.example.test",
            "null",
        ] {
            assert!(enroll(RP_ID, &[origin]).is_err(), "{origin}");
        }
        assert!(enroll(RP_ID, &[]).is_err());
        assert!(enroll(RP_ID, &[ORIGIN, ORIGIN]).is_err());
        for rp_id in [
            "",
            "test",
            "localhost",
            "192.0.2.1",
            "192.0.2.0x1",
            "2001:db8::1",
            "[2001:db8::1]",
            "Gateway.example.test",
            "gateway.example.test.",
            "gateway_1.example.test",
            "https://gateway.example.test",
            "gateway.example.test:8443",
        ] {
            let origin = format!("https://{rp_id}");
            assert!(enroll(rp_id, &[&origin]).is_err(), "{rp_id}");
        }
    }

    #[test]
    fn a_key_that_is_no_point_of_the_curve_cannot_be_enrolled() {
        let enroll =
            |bytes: &[u8]| Passkey::new(&STANDARD.encode(bytes), RP_ID, vec![ORIGIN.to_owned()]);
        let good = STANDARD.decode(PUBLIC).unwrap();
        enroll(&good).unwrap();
        let mut off = good.clone();
        off[64] ^= 1;
        let mut compressed = good[..33].to_vec();
        compressed[0] = 0x03;
        let mut hybrid = good.clone();
        hybrid[0] = 0x07;
        let zero = [&[4][..], &[0; 64]].concat();
        for bad in [&off, &compressed, &hybrid, &zero, &vec![0], &vec![0; 65]] {
            assert!(enroll(bad).is_err(), "{bad:?}");
        }
        // An Ed25519 key.
        assert!(enroll(&[7; 32]).is_err());
        let unpadded = PUBLIC.trim_end_matches('=');
        assert!(Passkey::new(unpadded, RP_ID, vec![ORIGIN.to_owned()]).is_err());
    }
}
