//! A passkey in software, with the browser around it. For tests only: these private keys are
//! public.

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ring::digest::{digest, SHA256};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use routerd_protocol::common::{Sha256, Text};
use routerd_protocol::transaction::{Approval, ApprovalScheme, Signature};
use serde_json::{json, Value};

pub const RP_ID: &str = "gateway.example.test";
pub const ORIGIN: &str = "https://gateway.example.test";

/// Private and public halves, in base64.
const FIRST: [&str; 2] = [
    "gCqd8mT9hq1F2LqzQRGM8y3ElPoN1Qc7FH+t2CEpLpQ=",
    "BMZTFJWEKHSzt1q5rY35E6/wRZortnbjdldhQmIlr4tQp5e9EMhPdHNDMrvW5V4celdXoLovC7TJL4sksUKc6z0=",
];
const SECOND: [&str; 2] = [
    "RDY0WePV2zDdUqoEE2weChFpcBhW0oTKFgO3dJ5ajqs=",
    "BJ+m88dnIglbtIl//EeJPjtPlGHRkvmsFbJnW6sAA7lrTxTgstQ7qyyYj4/vpx3PCkIzn1gmSVJrAtN68eOn07o=",
];

fn sha256(bytes: &[u8]) -> Vec<u8> {
    digest(&SHA256, bytes).as_ref().to_vec()
}

/// What a passkey signs, before it does.
#[derive(Debug, Clone)]
pub struct Assertion {
    /// `authenticator_data`.
    pub data: Vec<u8>,
    /// `client_data`.
    pub client: Value,
}

impl Assertion {
    /// The answer to a page of the enrolled origin that asks about `message`.
    pub fn new(message: &[u8]) -> Self {
        let mut new = Self {
            data: vec![0; 37],
            client: json!({
                "type": "webauthn.get",
                "challenge": URL_SAFE_NO_PAD.encode(sha256(message)),
                "origin": ORIGIN,
                "crossOrigin": false,
            }),
        };
        new.set_rp_id(RP_ID);
        new.set_flags(0x05);
        new
    }

    pub fn set_rp_id(&mut self, rp_id: &str) {
        self.data[..32].copy_from_slice(&sha256(rp_id.as_bytes()));
    }

    pub fn set_flags(&mut self, flags: u8) {
        self.data[32] = flags;
    }
}

pub struct Authenticator {
    pair: EcdsaKeyPair,
    public: Vec<u8>,
}

impl Authenticator {
    fn new([private, public]: [&str; 2]) -> Self {
        let [private, public] = [private, public].map(|text| STANDARD.decode(text).unwrap());
        let pair = EcdsaKeyPair::from_private_key_and_public_key(
            &ECDSA_P256_SHA256_ASN1_SIGNING,
            &private,
            &public,
            &SystemRandom::new(),
        );
        Self {
            pair: pair.unwrap(),
            public,
        }
    }

    pub fn first() -> Self {
        Self::new(FIRST)
    }

    pub fn second() -> Self {
        Self::new(SECOND)
    }

    pub fn public_key(&self) -> String {
        STANDARD.encode(&self.public)
    }

    pub fn key_id(&self) -> Sha256 {
        let hex: String = sha256(&self.public)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Sha256::new(hex).unwrap()
    }

    pub fn sign(&self, assertion: &Assertion) -> Approval {
        self.sign_text(&assertion.data, assertion.client.to_string().as_bytes())
    }

    pub fn sign_text(&self, data: &[u8], client: &[u8]) -> Approval {
        let signed = [data, &sha256(client)].concat();
        let signature = self.pair.sign(&SystemRandom::new(), &signed).unwrap();
        Approval {
            key_id: self.key_id(),
            scheme: ApprovalScheme::Webauthn,
            signature: Signature::new(STANDARD.encode(signature)).unwrap(),
            authenticator_data: Some(Text::new(STANDARD.encode(data)).unwrap()),
            client_data: Some(Text::new(STANDARD.encode(client)).unwrap()),
        }
    }

    /// Approve what `message` says, on the enrolled page.
    pub fn approve(&self, message: &[u8]) -> Approval {
        self.sign(&Assertion::new(message))
    }
}
