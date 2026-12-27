//! Provenance: what was confirmed, on which device and with whose key.
//!
//! With every confirm the device signs a [`Provenance`] record with its own key: the domain
//! string `panoptikon-routerd/provenance/v1`, a zero byte and the canonical JSON (RFC 8785) of
//! the record. Whoever has the public key of the device can check it later.
//!
//! The signed record is a part of the last-known-good slot, so one durable write confirms a
//! change and stores its record. There is no record of a change that was not confirmed, and no
//! confirm that has lost its record. The cleanup after the confirm copies it to the generation,
//! where it stays when the slot is used again. That needs no key, so the guard and the settle
//! step can do it too.
//!
//! A signature proves the origin. It does not say that a document fits a device, and it does
//! not protect against somebody who can use the key of the device.

use routerd_protocol::common::{Challenge, Generation, Sha256, Uuid};
use routerd_protocol::desired_state::SchemaVersion;
use routerd_protocol::transaction::{
    Approval, ApprovalPurpose, ApprovalStatement, DeviceSignature, EvidenceType, Signature,
};
use routerd_protocol::ProtocolError;
use serde::{Deserialize, Deserializer, Serialize};

use crate::canonical::to_canonical;
use crate::engine::{DevicePurpose, DeviceSigner};
use crate::keys::PublicKey;
use crate::object::Object;

/// One confirm. `transaction_id`, `boot_id`, `plan_digest` and `challenge` are here so that the
/// signature of the approver can be checked too, see [`statement`](Self::statement).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub device_id: Uuid,
    pub store_epoch: Uuid,
    pub boot_id: Uuid,
    pub transaction_id: Uuid,
    pub generation: Generation,
    pub base_generation: Generation,
    pub document_digest: Sha256,
    pub manifest_digest: Sha256,
    pub plan_digest: Sha256,
    /// The confirm challenge. It is used up.
    pub challenge: Challenge,
    pub schema: SchemaVersion,
    pub routerd_version: String,
    pub adapter_version: String,
    pub evidence_type: EvidenceType,
    /// `null` unless the evidence is `operator_signed`.
    #[serde(deserialize_with = "approval")]
    pub approval: Option<Approval>,
    /// Hash of the last journal entry before the confirm, which has the hash of the one before
    /// it and so on. `null` if the journal had no readable entry.
    #[serde(deserialize_with = "Option::deserialize")]
    pub journal_hash: Option<Sha256>,
}

/// Without this an array would be an approval, and a missing field would be `null`.
fn approval<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Approval>, D::Error> {
    let found = Option::<Object<Approval>>::deserialize(from)?;
    Ok(found.map(|Object(approval)| approval))
}

/// A signature of the device that has to be one object with nothing else in it.
pub fn device_signature<'de, D: Deserializer<'de>>(from: D) -> Result<DeviceSignature, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fields {
        key_id: Sha256,
        signature: Signature,
    }
    let Object(Fields { key_id, signature }) = Object::deserialize(from)?;
    Ok(DeviceSignature { key_id, signature })
}

fn record<'de, D: Deserializer<'de>>(from: D) -> Result<Provenance, D::Error> {
    Object::deserialize(from).map(|Object(record)| record)
}

impl Provenance {
    /// What the approver has signed, if `approval` is there.
    pub fn statement(&self) -> ApprovalStatement {
        ApprovalStatement {
            purpose: ApprovalPurpose::Confirm,
            device_id: self.device_id.clone(),
            store_epoch: self.store_epoch.clone(),
            boot_id: self.boot_id.clone(),
            transaction_id: self.transaction_id.clone(),
            generation: self.generation,
            base_generation: self.base_generation,
            document_digest: self.document_digest.clone(),
            plan_digest: self.plan_digest.clone(),
            challenge: self.challenge.clone(),
        }
    }

    pub fn sign(
        self,
        signer: &(dyn DeviceSigner + Send + Sync),
    ) -> Result<SignedProvenance, ProtocolError> {
        Ok(SignedProvenance {
            device_signature: signer.sign(DevicePurpose::Provenance, &to_canonical(&self)?)?,
            record: self,
        })
    }
}

/// A record with the signature of the device over it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedProvenance {
    #[serde(deserialize_with = "record")]
    pub record: Provenance,
    #[serde(deserialize_with = "device_signature")]
    pub device_signature: DeviceSignature,
}

impl SignedProvenance {
    /// Whether the owner of this key has signed the record as it is. This is about the
    /// signature of the device only, and not about the one of the approver.
    pub fn verify(&self, device: &PublicKey) -> Result<(), ProtocolError> {
        device.verify_device(
            DevicePurpose::Provenance,
            &to_canonical(&self.record)?,
            &self.device_signature,
        )
    }
}

/// The signature here was made with another implementation (OpenSSL).
#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::confirm::{signed_message, ApprovalVerifier};
    use crate::keys::{Approvers, SigningKey};

    /// RFC 8032, section 7.1, tests 1 and 2: the device and the approver.
    const DEVICE: &str = "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=";
    const DEVICE_SEED: [u8; 32] = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c,
        0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae,
        0x7f, 0x60,
    ];
    const APPROVER_SEED: [u8; 32] = [
        0x4c, 0xcd, 0x08, 0x9b, 0x28, 0xff, 0x96, 0xda, 0x9d, 0xb6, 0xc3, 0x46, 0xec, 0x11, 0x4e,
        0x0f, 0x5b, 0x8a, 0x31, 0x9f, 0x35, 0xab, 0xa6, 0x24, 0xda, 0x8c, 0xf6, 0xed, 0x4f, 0xb8,
        0xa6, 0xfb,
    ];
    /// In the order of RFC 8785.
    const RECORD: &str = "{\"adapter_version\":\"4.5.6\",\
        \"approval\":{\"key_id\":\"39f713d0a644253f04529421b9f51b9b08979d08295959c4f3990ee617f5139f\",\
        \"scheme\":\"ed25519\",\
        \"signature\":\"Du758uf8h52Tp6ln1mS8XxiyeFXaAnAoG28JXYo/TNcCLcrcejfxTlQwGD0pmNSuB4ve3TgsC+J58xdZ8cUfAQ==\"},\
        \"base_generation\":1,\"boot_id\":\"00000000-0000-4000-8000-00000000000b\",\
        \"challenge\":\"0123456789abcdef0123456789abcdef\",\
        \"device_id\":\"00000000-0000-4000-8000-00000000000d\",\
        \"document_digest\":\"1111111111111111111111111111111111111111111111111111111111111111\",\
        \"evidence_type\":\"operator_signed\",\"generation\":2,\
        \"journal_hash\":\"4444444444444444444444444444444444444444444444444444444444444444\",\
        \"manifest_digest\":\"3333333333333333333333333333333333333333333333333333333333333333\",\
        \"plan_digest\":\"2222222222222222222222222222222222222222222222222222222222222222\",\
        \"routerd_version\":\"1.2.3\",\"schema\":\"panoptikon.routerd/v1\",\
        \"store_epoch\":\"00000000-0000-4000-8000-00000000000e\",\
        \"transaction_id\":\"00000000-0000-4000-8000-000000000064\"}";
    const SIGNATURE: &str = "WohMER8b0b694vytnGPked/YgP7zA1KQN+aivYV3QC/UGbjUDgZe68HA0Fkp\
        2L7h2K9Pg8vqIdaN2KvxjbrvCQ==";

    fn key(seed: &[u8; 32]) -> SigningKey {
        SigningKey::from_seed(seed).unwrap()
    }

    fn device() -> PublicKey {
        DEVICE.to_owned().try_into().unwrap()
    }

    fn unapproved() -> Provenance {
        let uuid = |n: u64| Uuid::new(format!("00000000-0000-4000-8000-{n:012x}")).unwrap();
        let sha256 = |digit: &str| Sha256::new(digit.repeat(64)).unwrap();
        Provenance {
            device_id: uuid(0xd),
            store_epoch: uuid(0xe),
            boot_id: uuid(0xb),
            transaction_id: uuid(100),
            generation: Generation::new(2).unwrap(),
            base_generation: Generation::new(1).unwrap(),
            document_digest: sha256("1"),
            manifest_digest: sha256("3"),
            plan_digest: sha256("2"),
            challenge: Challenge::new("0123456789abcdef0123456789abcdef").unwrap(),
            schema: SchemaVersion::V1,
            routerd_version: "1.2.3".to_owned(),
            adapter_version: "4.5.6".to_owned(),
            evidence_type: EvidenceType::OperatorSigned,
            approval: None,
            journal_hash: Some(sha256("4")),
        }
    }

    fn approved() -> Provenance {
        let record = unapproved();
        let approval = key(&APPROVER_SEED).approve(&record.statement()).unwrap();
        Provenance {
            approval: Some(approval),
            ..record
        }
    }

    fn signed() -> SignedProvenance {
        approved().sign(&key(&DEVICE_SEED)).unwrap()
    }

    #[test]
    fn a_record_and_its_signature_match_the_vector() {
        let signed = signed();
        assert_eq!(to_canonical(&signed.record).unwrap(), RECORD);
        assert_eq!(signed.device_signature.signature.as_str(), SIGNATURE);
        assert_eq!(signed.device_signature.key_id, *device().key_id());
        signed.verify(&device()).unwrap();

        // The approver has signed the same change.
        let mut approvers = Approvers::default();
        approvers.enroll(key(&APPROVER_SEED).public().clone());
        let message = signed_message(&signed.record.statement()).unwrap();
        let approval = signed.record.approval.as_ref().unwrap();
        approvers.verify(&message, approval).unwrap();
    }

    #[test]
    fn a_change_of_any_field_and_another_key_are_refused() {
        let good = serde_json::to_value(signed()).unwrap();
        let read = |value: &Value| serde_json::from_value::<SignedProvenance>(value.clone());
        read(&good).unwrap().verify(&device()).unwrap();
        let zeros = "0".repeat(64);
        let other = "00000000-0000-4000-8000-0000000000ff";
        let changes = [
            ("device_id", json!(other)),
            ("store_epoch", json!(other)),
            ("boot_id", json!(other)),
            ("transaction_id", json!(other)),
            ("generation", json!(3)),
            ("base_generation", json!(0)),
            ("document_digest", json!(zeros)),
            ("manifest_digest", json!(zeros)),
            ("plan_digest", json!(zeros)),
            ("challenge", json!("0".repeat(32))),
            ("routerd_version", json!("1.2.4")),
            ("adapter_version", json!("")),
            ("evidence_type", json!("local")),
            ("approval", Value::Null),
            ("journal_hash", Value::Null),
        ];
        // The schema has one value.
        let fields = good["record"].as_object().unwrap().len();
        assert_eq!(changes.len() + 1, fields);
        for (field, value) in changes {
            let mut bad = good.clone();
            assert_ne!(bad["record"][field], value, "{field}");
            bad["record"][field] = value;
            assert!(read(&bad).unwrap().verify(&device()).is_err(), "{field}");
        }

        let stranger = key(&APPROVER_SEED);
        assert!(signed().verify(stranger.public()).is_err());
        let mut renamed = approved().sign(&stranger).unwrap();
        assert!(renamed.verify(&device()).is_err());
        renamed.device_signature.key_id = device().key_id().clone();
        assert!(renamed.verify(&device()).is_err());
        // The same text, signed for something else.
        for purpose in [DevicePurpose::Plan, DevicePurpose::Backup] {
            let text = to_canonical(&approved()).unwrap();
            let signature = DeviceSigner::sign(&key(&DEVICE_SEED), purpose, &text).unwrap();
            let moved = SignedProvenance {
                record: approved(),
                device_signature: signature,
            };
            assert!(moved.verify(&device()).is_err(), "{purpose:?}");
        }
    }

    /// The values in the order of the declaration, which is a struct for serde.
    fn listed(value: &Value, fields: &str) -> Value {
        let fields: Vec<&str> = fields.split_whitespace().collect();
        assert_eq!(fields.len(), value.as_object().unwrap().len());
        json!(fields
            .into_iter()
            .map(|field| value.get(field).expect(field))
            .collect::<Vec<_>>())
    }

    #[test]
    fn a_record_has_one_form() {
        let good = serde_json::to_string(&signed()).unwrap();
        let read = |text: &str| serde_json::from_str::<SignedProvenance>(text);
        assert_eq!(read(&good).unwrap(), signed());
        let value: Value = serde_json::from_str(&good).unwrap();
        for (inner, fields) in [
            (
                "/record",
                "device_id store_epoch boot_id transaction_id generation base_generation document_digest \
                 manifest_digest plan_digest challenge schema routerd_version adapter_version \
                 evidence_type approval journal_hash",
            ),
            ("/record/approval", "key_id scheme signature"),
            ("/device_signature", "key_id signature"),
        ] {
            let mut bad = value.clone();
            let found = bad.pointer_mut(inner).unwrap();
            *found = listed(found, fields);
            assert!(read(&bad.to_string()).is_err(), "{inner}");
            let mut bad = value.clone();
            bad.pointer_mut(inner).unwrap()["more"] = json!(1);
            assert!(read(&bad.to_string()).is_err(), "{inner}");
        }
        let whole = listed(&value, "record device_signature").to_string();
        assert!(serde_json::from_str::<Object<SignedProvenance>>(&whole).is_err());
        for field in ["approval", "journal_hash", "device_id"] {
            let mut bad = value.clone();
            bad["record"].as_object_mut().unwrap().remove(field);
            assert!(read(&bad.to_string()).is_err(), "{field}");
        }
        for twice in ["\"generation\":2", "\"evidence_type\":\"operator_signed\""] {
            let bad = good.replacen(twice, &format!("{twice},{twice}"), 1);
            assert!(bad != good && read(&bad).is_err(), "{twice}");
        }
    }
}
