//! Ed25519 keys: those of the approvers and the one of the device.
//!
//! Both sign canonical JSON behind a domain string and a zero byte, so a signature for one
//! purpose is worth nothing for another. A public key and a signature are standard base64
//! with padding on the wire and in files. A key ID is the SHA-256 of the 32 raw bytes of
//! the public key.
//!
//! For a given length of the public input, the time to sign must not depend on the private key,
//! which `ring` takes care of. The length itself may show in the time. Verification takes public
//! input only, so its time may depend on it.

use std::collections::BTreeSet;
use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use routerd_protocol::common::Sha256;
use routerd_protocol::transaction::{
    Approval, ApprovalScheme, ApprovalStatement, DeviceSignature, Signature,
};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::canonical::sha256;
use crate::confirm::{signed_message, ApprovalVerifier};
use crate::engine::DeviceSigner;

const PLAN_DOMAIN: &str = "panoptikon-routerd/plan/v1";

/// The y coordinates of the points of small order. A signature that fits one of these keys
/// can be made without a private key.
const SMALL_ORDER: [[u8; 32]; 5] = [
    [0; 32],
    [
        1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0,
    ],
    [
        0x26, 0xe8, 0x95, 0x8f, 0xc2, 0xb2, 0x27, 0xb0, 0x45, 0xc3, 0xf4, 0x89, 0xf2, 0xef, 0x98,
        0xf0, 0xd5, 0xdf, 0xac, 0x05, 0xd3, 0xc6, 0x33, 0x39, 0xb1, 0x38, 0x02, 0x88, 0x6d, 0x53,
        0xfc, 0x05,
    ],
    [
        0xc7, 0x17, 0x6a, 0x70, 0x3d, 0x4d, 0xd8, 0x4f, 0xba, 0x3c, 0x0b, 0x76, 0x0d, 0x10, 0x67,
        0x0f, 0x2a, 0x20, 0x53, 0xfa, 0x2c, 0x39, 0xcc, 0xc6, 0x4e, 0xc7, 0xfd, 0x77, 0x92, 0xac,
        0x03, 0x7a,
    ],
    [
        0xec, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0x7f,
    ],
];

fn invalid(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ApprovalInvalid, message)
}

/// The only spelling of these bytes. The decoder refuses missing padding and stray bits.
fn decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    STANDARD.decode(text).ok()?.try_into().ok()
}

/// Domain string, zero byte and canonical JSON: what every key here signs.
pub(crate) fn message(domain: &str, canonical: &str) -> Vec<u8> {
    [domain.as_bytes(), &[0], canonical.as_bytes()].concat()
}

/// What the device signs for a plan. `text` is the result of
/// [`signed_text`](crate::engine::signed_text).
pub fn plan_message(text: &str) -> Vec<u8> {
    message(PLAN_DOMAIN, text)
}

/// A public key that only the owner of a private key can sign for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicKey {
    bytes: [u8; 32],
    key_id: Sha256,
}

impl PublicKey {
    fn new(bytes: [u8; 32]) -> Result<Self, ProtocolError> {
        // The highest bit is the sign of x.
        let mut y = bytes;
        y[31] &= 0x7f;
        // The field has the order 2^255 - 19.
        let is_reduced = y[0] < 0xed || y[31] != 0x7f || y[1..31].iter().any(|b| *b != 0xff);
        if !is_reduced || SMALL_ORDER.contains(&y) {
            return Err(invalid("this public key is not safe to use"));
        }
        Ok(Self {
            bytes,
            key_id: sha256(&bytes)?,
        })
    }

    /// The fingerprint that a person can compare.
    pub fn key_id(&self) -> &Sha256 {
        &self.key_id
    }

    /// Strict: the scalar has to be reduced and the point has one encoding, so nobody can
    /// turn a signature into another one that is valid too.
    pub fn verify(&self, message: &[u8], signature: &Signature) -> Result<(), ProtocolError> {
        let signature = decode::<64>(signature.as_str())
            .ok_or_else(|| invalid("an ed25519 signature is 64 bytes in base64"))?;
        UnparsedPublicKey::new(&ED25519, &self.bytes)
            .verify(message, &signature)
            .map_err(|_| invalid("the signature does not fit this change"))
    }
}

impl TryFrom<String> for PublicKey {
    type Error = ProtocolError;

    fn try_from(text: String) -> Result<Self, ProtocolError> {
        Self::new(decode(&text).ok_or_else(|| invalid("a public key is 32 bytes in base64"))?)
    }
}

impl From<PublicKey> for String {
    fn from(key: PublicKey) -> Self {
        key.to_string()
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&STANDARD.encode(self.bytes))
    }
}

/// A key pair: the one of the device, or the one of a standalone signer.
pub struct SigningKey {
    pair: Ed25519KeyPair,
    public: PublicKey,
}

impl SigningKey {
    /// The seed is the private key of RFC 8032.
    pub fn from_seed(seed: &[u8; 32]) -> Result<Self, ProtocolError> {
        let pair = Ed25519KeyPair::from_seed_unchecked(seed)
            .map_err(|_| ProtocolError::new(ErrorCode::Internal, "the key cannot be used"))?;
        let bytes: [u8; 32] = pair
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| invalid("a public key is 32 bytes"))?;
        Ok(Self {
            public: PublicKey::new(bytes)?,
            pair,
        })
    }

    pub fn public(&self) -> &PublicKey {
        &self.public
    }

    fn sign(&self, message: &[u8]) -> Result<Signature, ProtocolError> {
        Signature::new(STANDARD.encode(self.pair.sign(message)))
    }

    /// Sign as an approver. What the statement says has to come from the device.
    pub fn approve(&self, statement: &ApprovalStatement) -> Result<Approval, ProtocolError> {
        Ok(Approval {
            key_id: self.public.key_id.clone(),
            scheme: ApprovalScheme::Ed25519,
            signature: self.sign(&signed_message(statement)?)?,
            authenticator_data: None,
            client_data: None,
        })
    }
}

impl DeviceSigner for SigningKey {
    fn sign(&self, message: &str) -> Result<DeviceSignature, ProtocolError> {
        Ok(DeviceSignature {
            key_id: self.public.key_id.clone(),
            signature: self.sign(&plan_message(message))?,
        })
    }
}

/// The public keys whose owners may approve a change. Without any, no approval is valid.
///
/// No request of Core leads here. The keys change only on the device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approvers {
    #[serde(deserialize_with = "distinct")]
    ed25519: BTreeSet<PublicKey>,
}

/// A key that is there twice means that somebody else has edited the list.
fn distinct<'de, D: Deserializer<'de>>(from: D) -> Result<BTreeSet<PublicKey>, D::Error> {
    let listed = Vec::<PublicKey>::deserialize(from)?;
    let count = listed.len();
    let keys = BTreeSet::from_iter(listed);
    if keys.len() < count {
        return Err(D::Error::custom("a key is listed twice"));
    }
    Ok(keys)
}

impl Approvers {
    /// `false` if the key was enrolled already.
    pub fn enroll(&mut self, key: PublicKey) -> bool {
        self.ed25519.insert(key)
    }

    /// `false` if there is no such key.
    pub fn remove(&mut self, key_id: &Sha256) -> bool {
        let before = self.ed25519.len();
        self.ed25519.retain(|key| key.key_id != *key_id);
        self.ed25519.len() < before
    }

    pub fn keys(&self) -> impl ExactSizeIterator<Item = &PublicKey> {
        self.ed25519.iter()
    }
}

impl ApprovalVerifier for Approvers {
    fn verify(&self, message: &[u8], approval: &Approval) -> Result<(), ProtocolError> {
        if approval.scheme != ApprovalScheme::Ed25519 {
            return Err(invalid("this device accepts ed25519 approvals only"));
        }
        self.keys()
            .find(|key| key.key_id == approval.key_id)
            .ok_or_else(|| invalid("the approver key is not enrolled"))?
            .verify(message, &approval.signature)
    }
}

/// The signatures here were made with another implementation (OpenSSL).
#[cfg(test)]
mod tests {
    use routerd_protocol::common::{Challenge, Generation, Text, Uuid};
    use routerd_protocol::transaction::ApprovalPurpose;

    use super::*;

    /// RFC 8032, section 7.1, test 1.
    const SEED: [u8; 32] = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c,
        0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae,
        0x7f, 0x60,
    ];
    const PUBLIC: &str = "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=";
    const KEY_ID: &str = "21fe31dfa154a261626bf854046fd2271b7bed4b6abe45aa58877ef47f9721b9";
    const EMPTY: &str = "5VZDAMNgrHKQhuLMgG6CioSHfx645dl02HPgZSJJAVVfuIIVkKM7rMYeOXAc+bRr\
                         0lv18FlbviRlUUFDjnoQCw==";
    const CONFIRM: &str = "AFtcV6jZp21fKanNy7q5Dkemc4y80XOi9MuLKJ80kJ+Yz/Px4dcbXjsGdPFwr69I\
                           x5UoF3o3m+Bgd8fCYFiRDA==";
    /// The same with the order of the group added to the scalar.
    const CONFIRM_MALLEATED: &str = "AFtcV6jZp21fKanNy7q5Dkemc4y80XOi9MuLKJ80kJ+Fo+lO/DouthGj\
                                     a5RPqY5dx5UoF3o3m+Bgd8fCYFiRHA==";
    const APPLY: &str = "zjWDu01rXfbNj25U0smwrEG1A2W7A+HczHxtXK29Hjc46ng7GQXlLzr/w5Ez6eh9\
                         THtDMUNjHjjA0zVXY0ECBw==";
    /// Over the text `{"valid":true}`.
    const PLAN: &str = "5McE/nh14N6VaYPBYVXDkTBvCO1sBbr4G+M25QrEnC2Gb7+CKACysOUoQ188c9wy\
                        kA6+dgtH3XOL6fNHizl5CA==";
    /// In the order of RFC 8785.
    const STATEMENT: &str = "{\"base_generation\":1,\
        \"boot_id\":\"00000000-0000-4000-8000-00000000000b\",\
        \"challenge\":\"0123456789abcdef0123456789abcdef\",\
        \"device_id\":\"00000000-0000-4000-8000-00000000000d\",\
        \"document_digest\":\"1111111111111111111111111111111111111111111111111111111111111111\",\
        \"generation\":2,\
        \"plan_digest\":\"2222222222222222222222222222222222222222222222222222222222222222\",\
        \"purpose\":\"panoptikon-routerd/confirm/v1\",\
        \"store_epoch\":\"00000000-0000-4000-8000-00000000000e\",\
        \"transaction_id\":\"00000000-0000-4000-8000-000000000064\"}";

    fn statement(purpose: ApprovalPurpose) -> ApprovalStatement {
        let uuid = |n: u64| Uuid::new(format!("00000000-0000-4000-8000-{n:012x}")).unwrap();
        ApprovalStatement {
            purpose,
            device_id: uuid(0xd),
            store_epoch: uuid(0xe),
            boot_id: uuid(0xb),
            transaction_id: uuid(100),
            generation: Generation::new(2).unwrap(),
            base_generation: Generation::new(1).unwrap(),
            document_digest: Sha256::new("1".repeat(64)).unwrap(),
            plan_digest: Sha256::new("2".repeat(64)).unwrap(),
            challenge: Challenge::new("0123456789abcdef0123456789abcdef").unwrap(),
        }
    }

    fn key() -> SigningKey {
        SigningKey::from_seed(&SEED).unwrap()
    }

    fn enrolled() -> Approvers {
        let mut approvers = Approvers::default();
        assert!(approvers.enroll(PUBLIC.to_owned().try_into().unwrap()));
        approvers
    }

    fn refusal(approvers: &Approvers, message: &[u8], approval: &Approval) -> String {
        let error = approvers.verify(message, approval).unwrap_err();
        assert_eq!(error.code, ErrorCode::ApprovalInvalid);
        error.message.to_string()
    }

    #[test]
    fn keys_and_signatures_match_the_vectors() {
        let key = key();
        assert_eq!(key.public().to_string(), PUBLIC);
        assert_eq!(key.public().key_id().as_str(), KEY_ID);
        assert_eq!(key.sign(b"").unwrap().as_str(), EMPTY);

        let confirm = signed_message(&statement(ApprovalPurpose::Confirm)).unwrap();
        let expected = format!("panoptikon-routerd/confirm/v1\0{STATEMENT}");
        assert_eq!(String::from_utf8(confirm).unwrap(), expected);
        for (purpose, signature) in [
            (ApprovalPurpose::Confirm, CONFIRM),
            (ApprovalPurpose::Apply, APPLY),
        ] {
            let statement = statement(purpose);
            let approval = key.approve(&statement).unwrap();
            assert_eq!(approval.key_id.as_str(), KEY_ID);
            assert_eq!(approval.signature.as_str(), signature);
            let message = signed_message(&statement).unwrap();
            enrolled().verify(&message, &approval).unwrap();
        }

        let plan = DeviceSigner::sign(&key, "{\"valid\":true}").unwrap();
        assert_eq!(plan.key_id.as_str(), KEY_ID);
        assert_eq!(plan.signature.as_str(), PLAN);
    }

    #[test]
    fn only_the_exact_signature_of_an_enrolled_key_is_accepted() {
        let approvers = enrolled();
        let good = key().approve(&statement(ApprovalPurpose::Confirm)).unwrap();
        let message = signed_message(&statement(ApprovalPurpose::Confirm)).unwrap();
        approvers.verify(&message, &good).unwrap();

        let unpadded = CONFIRM.trim_end_matches('=');
        // The last character has bits that are not part of the signature.
        let stray = CONFIRM.replace("DA==", "DB==");
        for text in [
            CONFIRM_MALLEATED,
            APPLY,
            EMPTY,
            unpadded,
            &stray,
            &CONFIRM[4..],
            "c2lnbmF0dXJl",
            "simulated",
        ] {
            let bad = Approval {
                signature: Signature::new(text).unwrap(),
                ..good.clone()
            };
            refusal(&approvers, &message, &bad);
        }
        let apply = signed_message(&statement(ApprovalPurpose::Apply)).unwrap();
        refusal(&approvers, &apply, &good);

        let passkey = Approval {
            scheme: ApprovalScheme::Webauthn,
            authenticator_data: Some(Text::new("x").unwrap()),
            client_data: Some(Text::new("x").unwrap()),
            ..good.clone()
        };
        assert!(refusal(&approvers, &message, &passkey).contains("ed25519"));

        assert!(refusal(&Approvers::default(), &message, &good).contains("not enrolled"));
        let mut removed = approvers;
        assert!(removed.remove(&good.key_id) && !removed.remove(&good.key_id));
        assert!(refusal(&removed, &message, &good).contains("not enrolled"));
    }

    /// The eight points of small order, computed as the multiples of a point of order 8. They
    /// are those of the table in libsodium 1.0.18. This list does not come from the code above.
    const LOW_ORDER: [&str; 8] = [
        // Order 1, 2 and 4.
        "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        "7P///////////////////////////////////////38=",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIA=",
        // Order 8.
        "JuiVj8KyJ7BFw/SJ8u+Y8NXfrAXTxjM5sTgCiG1T/AU=",
        "JuiVj8KyJ7BFw/SJ8u+Y8NXfrAXTxjM5sTgCiG1T/IU=",
        "xxdqcD1N2E+6PAt2DRBnDyogU/osOczGTsf9d5KsA3o=",
        "xxdqcD1N2E+6PAt2DRBnDyogU/osOczGTsf9d5KsA/o=",
    ];

    /// Other spellings: x = 0 with a sign, and y that is not below 2^255 - 19.
    const SECOND_SPELLING: [&str; 4] = [
        "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIA=",
        "7P////////////////////////////////////////8=",
        "7f///////////////////////////////////////38=",
        "7v///////////////////////////////////////38=",
    ];

    /// With the neutral element as the key, S = 1 and R = B fit every message.
    #[test]
    fn a_key_that_anybody_can_sign_for_is_refused() {
        let mut base = [0x66; 32];
        base[0] = 0x58;
        let mut forged = [0; 64];
        forged[..32].copy_from_slice(&base);
        forged[32] = 1;
        let neutral = decode::<32>(LOW_ORDER[0]).unwrap();
        let accepts = UnparsedPublicKey::new(&ED25519, &neutral).verify(b"any", &forged);
        assert!(accepts.is_ok(), "this test does not show what it should");

        for text in LOW_ORDER.into_iter().chain(SECOND_SPELLING) {
            assert!(decode::<32>(text).is_some());
            assert!(PublicKey::try_from(text.to_owned()).is_err(), "{text}");
        }
        // 2^255 - 19 and 2^255 - 18 are other spellings of 0 and 1.
        for low in 0xed..=0xff {
            let mut bytes = [0xff; 32];
            bytes[0] = low;
            assert!(PublicKey::new(bytes).is_err());
            bytes[31] = 0x7f;
            assert!(PublicKey::new(bytes).is_err());
        }
    }

    #[test]
    fn a_list_of_keys_has_one_form() {
        let approvers = enrolled();
        let text = serde_json::to_string(&approvers).unwrap();
        assert_eq!(text, format!("{{\"ed25519\":[\"{PUBLIC}\"]}}"));
        assert_eq!(serde_json::from_str::<Approvers>(&text).unwrap(), approvers);
        let neutral = LOW_ORDER[0];
        for damaged in [
            "{}".to_owned(),
            "{\"ed25519\":[],\"webauthn\":[]}".to_owned(),
            format!("{{\"ed25519\":[\"{neutral}\"]}}"),
            format!("{{\"ed25519\":[\"{PUBLIC}\",\"{PUBLIC}\"]}}"),
            format!("{{\"ed25519\":[],\"ed25519\":[\"{PUBLIC}\"]}}"),
            format!("{{\"ed25519\":[\"{}\"]}}", PUBLIC.trim_end_matches('=')),
        ] {
            assert!(serde_json::from_str::<Approvers>(&damaged).is_err());
        }
    }
}
