//! What the signer is asked to sign, and whether it may.
//!
//! ```json
//! {"format": "panoptikon-signer/request/v1",
//!  "plan": {"plan_digest": "...", "device_signature": {"key_id": "...", "signature": "..."}},
//!  "statement": {"purpose": "panoptikon-routerd/confirm/v1", "device_id": "..."}}
//! ```
//!
//! `plan` is the whole result of `config.plan` as the device has sent it, from before the change
//! was staged. `statement` is the whole [`ApprovalStatement`]. Core makes this file, so nothing
//! in it is true before [`Request::verify`] has compared it with the signature of the device:
//!
//! | Statement | Has to be |
//! |---|---|
//! | `device_id` | A device that an operator has pinned. The plan is signed with its key. |
//! | `store_epoch` | `base.store_epoch` of the plan |
//! | `base_generation` | `base.confirmed_generation` |
//! | `generation` | The number after `base.head_generation` |
//! | `plan_digest` | `plan_digest` of the plan |
//! | `document_digest` | The one from which, with everything that the plan says about the change, that `plan_digest` follows, see [`PlanContent`]. The plan has no document digest of its own. |
//!
//! The device computes the digest of the transaction at the stage, from the same parts. So a plan
//! that it has signed at another time, when it would have described the same document in another
//! way, does not fit either.
//!
//! `boot_id`, `transaction_id` and `challenge` are not in a plan. Nothing here can tell whether
//! they are right. The device compares the signature with a statement of its own, so with a wrong
//! one it accepts nothing.

use std::fmt::Write as _;

use anyhow::{ensure, Context, Result};
use routerd_engine::engine::{signed_text, PlanContent};
use routerd_engine::{DevicePurpose, PublicKey, SigningKey};
use routerd_protocol::capabilities::Disruption;
use routerd_protocol::common::{Sha256, MAX_FRAME_BYTES};
use routerd_protocol::transaction::{
    Approval, ApprovalPurpose, ApprovalStatement, PlanReport, RiskClass,
};
use routerd_protocol::{ProtocolError, Wire};
use serde::{Deserialize, Serialize};

use super::store::Devices;
use crate::exact::{decode_exact, Shown};

/// Longest file that is read. A plan fits in a frame, and somebody may have indented it.
pub const MAX_REQUEST: u64 = 2 * MAX_FRAME_BYTES as u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Format {
    #[serde(rename = "panoptikon-signer/request/v1")]
    V1,
}

/// A request that nobody has checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    format: Format,
    plan: PlanReport,
    statement: ApprovalStatement,
}

impl Wire for Request {
    fn validate(&self) -> Result<(), ProtocolError> {
        let plan = self.plan.validate();
        plan.map_err(|error| error.within("/plan"))?;
        let statement = self.statement.validate();
        statement.map_err(|error| error.within("/statement"))
    }
}

/// A plan that a pinned device has signed, and the statement about exactly this plan.
#[derive(Debug)]
pub struct Verified {
    plan: PlanReport,
    statement: ApprovalStatement,
    device: PublicKey,
}

impl Request {
    pub fn new(plan: PlanReport, statement: ApprovalStatement) -> Self {
        Self {
            format: Format::V1,
            plan,
            statement,
        }
    }

    /// Read a request. There has to be nothing in it that is not understood here, at any depth:
    /// a field that is unknown to this program would be signed without being shown.
    pub fn decode(text: &[u8]) -> Result<Self> {
        decode_exact(text, "a signing request", "the contract")
    }

    /// Whether a pinned device has signed the plan, and the statement is about it. The refusals
    /// have no text from the request but IDs and digests.
    pub fn verify(self, devices: &Devices) -> Result<Verified> {
        let Self {
            plan, statement, ..
        } = self;
        let device_id = &statement.device_id;
        let device = devices.key(device_id).with_context(|| {
            format!(
                "refused, no key is pinned for device {device_id}. Compare its key on the device \
                 and use `device enroll`"
            )
        })?;
        device
            .verify_device(
                DevicePurpose::Plan,
                &signed_text(&plan)?,
                &plan.device_signature,
            )
            .map_err(|error| {
                anyhow::anyhow!(
                    "refused, device {device_id} has not signed this plan: {}",
                    error.message
                )
            })?;
        ensure!(
            plan.valid && plan.diagnostics.is_empty(),
            "refused, the device says that this configuration is not valid"
        );
        ensure!(
            !plan.no_change,
            "refused, the device says that this plan changes nothing, so there is nothing to \
             approve"
        );

        let base = &plan.base;
        let follows = PlanContent::of(&plan, &statement.document_digest).digest()?;
        for (field, fits) in [
            ("store_epoch", statement.store_epoch == base.store_epoch),
            (
                "base_generation",
                statement.base_generation == base.confirmed_generation,
            ),
            (
                "generation",
                Some(statement.generation) == base.head_generation.successor(),
            ),
            ("plan_digest", statement.plan_digest == plan.plan_digest),
            ("document_digest", follows == plan.plan_digest),
        ] {
            ensure!(
                fits,
                "refused, the statement is not about this plan: {field} does not fit. Whoever \
                 made this request shows one change and asks for another one"
            );
        }
        Ok(Verified {
            device: device.clone(),
            plan,
            statement,
        })
    }
}

const NO_VALUES: &str = "\
WARNING: the device has sent no differences, so the new values are NOT shown.
The resources and fields above are signed, but whoever made this request can
have put any values into them, and can have made it too long on purpose.
`sign` refuses it without --expected-document-digest. Compute that from a
document that you have from somewhere else, and do not copy it from here.";

/// Longest row of a difference without its mark. With it a row fits in 80 columns.
const ROW: usize = 72;

/// Show one line of the device. Core chooses some of the text, such as the description of a rule.
/// A terminal breaks a long line, and what comes then would look like a line of this program. So
/// it is broken here, and every row has a mark: `|` for a new line and `:` for the rest of it.
fn write_rows(out: &mut String, line: &str) -> std::fmt::Result {
    // Only ASCII from here on, so every place is one between two characters.
    let line = Shown(line).to_string();
    let (mut mark, mut rest) = ('|', line.as_str());
    while rest.len() > ROW {
        // After a space, but not after the sign at the begin.
        let space = rest[..ROW].rfind(' ').filter(|at| *at > 1);
        let (row, more) = rest.split_at(space.map_or(ROW, |at| at + 1));
        writeln!(out, "  {mark} {row}")?;
        (mark, rest) = (':', more);
    }
    writeln!(out, "  {mark} {rest}")
}

/// The word that an operator types to agree.
pub fn word(purpose: ApprovalPurpose) -> &'static str {
    match purpose {
        ApprovalPurpose::Confirm => "confirm",
        ApprovalPurpose::Apply => "apply",
    }
}

impl Verified {
    pub fn purpose(&self) -> ApprovalPurpose {
        self.statement.purpose
    }

    /// Whether the operator can know what is in the document: from the differences, or because
    /// they have it and bring its digest. Core decides how long a document is, so it can always
    /// get a plan without differences.
    pub fn check_document(&self, expected: Option<&Sha256>) -> Result<()> {
        match expected {
            Some(expected) => ensure!(
                *expected == self.statement.document_digest,
                "refused, this request is about another document than --expected-document-digest"
            ),
            None => ensure!(
                self.plan.state_diff.is_some(),
                "refused, the device has sent no differences, so nobody can see the new values. \
                 If you have the document from somewhere else than this request, compute its \
                 digest and use --expected-document-digest. `inspect` shows the rest of the plan"
            ),
        }
        Ok(())
    }

    /// Only for somebody who has seen the [`summary`](Self::summary) and agrees. `expected` is
    /// for [`check_document`](Self::check_document).
    pub fn sign(&self, key: &SigningKey, expected: Option<&Sha256>) -> Result<Approval> {
        self.check_document(expected)?;
        Ok(key.approve(&self.statement)?)
    }

    /// What an operator has to know, with the longest part first, so that the rest is next to
    /// the question. A warning comes last, where it cannot leave the screen.
    pub fn summary(&self) -> Result<String> {
        let Self {
            plan,
            statement,
            device,
        } = self;
        let mut out = String::new();
        match plan.state_diff.as_ref().map(|diff| diff.as_str()) {
            Some("") => writeln!(
                out,
                "The device says that no value in its configuration changes."
            )?,
            Some(diff) => {
                writeln!(
                    out,
                    "Differences (+ new, - gone, ~ changed, `:` goes on with the row above):"
                )?;
                for line in diff.split('\n') {
                    write_rows(&mut out, line)?;
                }
            }
            None => writeln!(out, "No differences, see the WARNING at the end.")?,
        }
        writeln!(out, "\nPlan with a valid signature of a pinned device")?;
        writeln!(out, "  Device:           {}", statement.device_id)?;
        writeln!(out, "  Device key:       {}", device.key_id())?;
        let purpose = match statement.purpose {
            ApprovalPurpose::Confirm => "CONFIRM: the change stays, also after a reboot",
            ApprovalPurpose::Apply => {
                "APPLY: the device may make the change. It goes back unless it is confirmed"
            }
        };
        writeln!(out, "  Purpose:          {purpose}")?;
        writeln!(
            out,
            "  Generation:       {} -> {} (confirmed -> new)",
            statement.base_generation, statement.generation
        )?;
        let risk = match plan.risk {
            RiskClass::Low => "low",
            RiskClass::High => "HIGH",
        };
        writeln!(out, "  Risk class:       {risk}")?;
        let management = if plan.management_touched {
            "TOUCHED: this change can cut off the access to the device"
        } else {
            "not touched"
        };
        writeln!(out, "  Management path:  {management}")?;
        writeln!(out, "  Affected resources:")?;
        for affected in &plan.affected {
            let disruption = match affected.disruption {
                Disruption::None => "interrupts nothing",
                Disruption::Sessions => "interrupts sessions",
                Disruption::Link => "interrupts the link",
            };
            write!(out, "    - {} ({disruption})", affected.resource)?;
            if let Some(summary) = &affected.summary {
                write!(out, ": {}", Shown(summary))?;
            }
            out.push('\n');
        }
        if plan.affected.is_empty() {
            writeln!(out, "    the device names none")?;
        }
        writeln!(out, "  External effects, which a revert does not undo:")?;
        for effect in &plan.external_effects {
            writeln!(out, "    - {}: {}", effect.resource, Shown(&effect.summary))?;
        }
        if plan.external_effects.is_empty() {
            writeln!(out, "    the device names none")?;
        }
        writeln!(out, "  Document digest:  {}", statement.document_digest)?;
        writeln!(out, "  Plan digest:      {}", statement.plan_digest)?;
        writeln!(out, "  Store epoch:      {}", statement.store_epoch)?;
        writeln!(
            out,
            "Not in the plan, checked only by the device when it gets the approval"
        )?;
        writeln!(out, "  Boot:             {}", statement.boot_id)?;
        writeln!(out, "  Transaction:      {}", statement.transaction_id)?;
        writeln!(out, "  Challenge:        {}", statement.challenge)?;
        if plan.state_diff.is_none() {
            writeln!(out, "\n{NO_VALUES}")?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use routerd_engine::confirm::{signed_message, ApprovalVerifier};
    use routerd_engine::{Approvers, DeviceSigner};
    use serde_json::{json, Value};

    use super::*;
    use crate::base::{approver, uuid};

    const DEVICE: &str = "device";

    const VALUES: &str = "~ firewall.filter.rules[1].action: \"drop\" -> \"accept\"\n\
                          + dns.resolver.host_overrides[nas].addresses: [\"192.0.2.66\"]";

    fn sha256(digit: &str) -> Sha256 {
        Sha256::new(digit.repeat(64)).unwrap()
    }

    fn devices(listed: &[(u64, &str)]) -> Devices {
        let entry = |(id, name): &(u64, &str)| json!({"device_id": uuid(*id), "public_key": approver(name).public()});
        let listed: Vec<_> = listed.iter().map(entry).collect();
        Devices::from_value(json!({"format": "panoptikon-signer/devices/v1", "devices": listed}))
            .unwrap()
    }

    fn pinned() -> Devices {
        devices(&[(0xd, DEVICE), (0xdd, "another device")])
    }

    /// A plan for the document `1111…` on generation 3, after two changes that went back. It has
    /// no digest and no signature yet.
    fn plan() -> Value {
        let base = json!({"store_epoch": uuid(0xe), "confirmed_generation": 3,
            "confirmed_digest": sha256("3"), "head_generation": 5});
        json!({
            "plan_digest": sha256("0"),
            "capability_digest": sha256("c"),
            "base": base,
            "valid": true,
            "no_change": false,
            "affected": [{"resource": "firewall.filter", "disruption": "sessions",
                "summary": "changed: rules"}],
            "diagnostics": [],
            "risk": "high",
            "management_touched": true,
            "external_effects": [{"resource": "dhcp.v4", "summary": "clients keep their leases"}],
        })
    }

    /// Sign it with the digest that it has.
    fn signed_as_it_is(mut plan: Value, name: &str) -> Value {
        plan["device_signature"] = json!({"key_id": sha256("0"), "signature": "-"});
        let mut report: PlanReport = serde_json::from_value(plan).unwrap();
        let text = signed_text(&report).unwrap();
        report.device_signature =
            DeviceSigner::sign(&approver(name), DevicePurpose::Plan, &text).unwrap();
        serde_json::to_value(report).unwrap()
    }

    /// Give it the digest for its document, and sign it as a device does.
    fn signed(mut plan: Value, name: &str) -> Value {
        plan["device_signature"] = json!({"key_id": sha256("0"), "signature": "-"});
        let report: PlanReport = serde_json::from_value(plan.clone()).unwrap();
        let digest = PlanContent::of(&report, &sha256("1")).digest();
        plan["plan_digest"] = json!(digest.unwrap());
        signed_as_it_is(plan, name)
    }

    fn statement(plan: &Value) -> Value {
        json!({
            "purpose": "panoptikon-routerd/confirm/v1",
            "device_id": uuid(0xd),
            "store_epoch": uuid(0xe),
            "boot_id": uuid(0xb),
            "transaction_id": uuid(100),
            "generation": 6,
            "base_generation": 3,
            "document_digest": sha256("1"),
            "plan_digest": plan["plan_digest"],
            "challenge": "0123456789abcdef0123456789abcdef",
        })
    }

    fn request(plan: Value) -> Value {
        let statement = statement(&plan);
        json!({"format": "panoptikon-signer/request/v1", "plan": plan, "statement": statement})
    }

    fn good() -> Value {
        request(signed(plan(), DEVICE))
    }

    fn check(request: &Value) -> Result<Verified> {
        Request::decode(request.to_string().as_bytes())?.verify(&pinned())
    }

    fn refusal(request: &Value) -> String {
        format!("{:#}", check(request).expect_err("it has to be refused"))
    }

    fn with(mut value: Value, place: &str, new: Value) -> Value {
        *value.pointer_mut(place).unwrap() = new;
        value
    }

    #[test]
    fn an_approval_fits_what_the_device_expects() {
        for purpose in ["confirm", "apply"] {
            let name = json!(format!("panoptikon-routerd/{purpose}/v1"));
            let request = with(good(), "/statement/purpose", name);
            let verified = check(&request).unwrap();
            assert_eq!(word(verified.purpose()), purpose);
            let operator = approver("operator");
            let approval = verified.sign(&operator, Some(&sha256("1"))).unwrap();
            let mut approvers = Approvers::default();
            approvers.enroll(operator.public().clone());
            let own: ApprovalStatement =
                serde_json::from_value(request["statement"].clone()).unwrap();
            let message = signed_message(&own).unwrap();
            approvers.verify(&message, &approval).unwrap();
        }
        // An operator may have indented it.
        let indented = format!("{:#}\n", good());
        Request::decode(indented.as_bytes()).unwrap();
    }

    /// `web/tests/unit/gateway-confirm.test.ts` checks that the UI writes exactly this file.
    #[test]
    fn the_request_file_of_the_confirm_ui_is_understood() {
        let file = include_str!("../../../web/tests/fixtures/signer-request.json");
        let request = Request::decode(file.as_bytes()).unwrap();
        assert_eq!(request.statement.purpose, ApprovalPurpose::Confirm);
        assert_eq!(request.plan.plan_digest, request.statement.plan_digest);
    }

    #[test]
    fn a_plan_needs_the_signature_of_the_pinned_device() {
        let is_unsigned = |request: &Value| {
            let text = refusal(request);
            assert!(text.contains("has not signed this plan"), "{text}");
        };
        // Everything that is shown, and the rest of the plan too.
        for (place, new) in [
            ("/plan/risk", json!("low")),
            ("/plan/management_touched", json!(false)),
            ("/plan/affected", json!([])),
            ("/plan/affected/0/resource", json!("dns.resolver")),
            ("/plan/affected/0/disruption", json!("none")),
            ("/plan/affected/0/summary", json!("changed: nothing")),
            ("/plan/external_effects", json!([])),
            ("/plan/external_effects/0/summary", json!("none")),
            ("/plan/plan_digest", json!(sha256("2"))),
            ("/plan/capability_digest", json!(sha256("d"))),
            ("/plan/base/store_epoch", json!(uuid(0xee))),
            ("/plan/base/confirmed_digest", json!(sha256("4"))),
            ("/plan/base/confirmed_generation", json!(4)),
            ("/plan/base/head_generation", json!(6)),
            ("/plan/valid", json!(false)),
            ("/plan/no_change", json!(true)),
            ("/plan/device_signature/key_id", json!(sha256("0"))),
            ("/plan/device_signature/signature", json!("-")),
        ] {
            is_unsigned(&with(good(), place, new));
        }
        let mut more = good();
        more["plan"]["state_diff"] = json!("nothing changes");
        is_unsigned(&more);
        // Every part of the values, and all of them.
        let mut with_values = plan();
        with_values["state_diff"] = json!(VALUES);
        let with_values = request(signed(with_values, DEVICE));
        check(&with_values).unwrap();
        for (old, new) in [
            ("192.0.2.66", "192.0.2.20"),
            ("\"accept\"", "\"drop\""),
            ("~", "+"),
            ("\n", " "),
            (VALUES, ""),
        ] {
            let values = VALUES.replacen(old, new, 1);
            assert_ne!(values, VALUES);
            is_unsigned(&with(
                with_values.clone(),
                "/plan/state_diff",
                json!(values),
            ));
        }
        let mut without = with_values.clone();
        without["plan"]
            .as_object_mut()
            .unwrap()
            .remove("state_diff");
        is_unsigned(&without);

        // The key of another device, with its own name and with the one of the pinned key.
        let mut other = request(signed(plan(), "another device"));
        is_unsigned(&other);
        other["plan"]["device_signature"]["key_id"] = json!(approver(DEVICE).public().key_id());
        is_unsigned(&other);
        is_unsigned(&with(good(), "/statement/device_id", json!(uuid(0xdd))));

        // A signature for another purpose.
        let mut report: PlanReport = serde_json::from_value(good()["plan"].clone()).unwrap();
        let text = signed_text(&report).unwrap();
        for purpose in [DevicePurpose::Backup, DevicePurpose::Provenance] {
            report.device_signature =
                DeviceSigner::sign(&approver(DEVICE), purpose, &text).unwrap();
            is_unsigned(&request(serde_json::to_value(&report).unwrap()));
        }

        let unknown = with(good(), "/statement/device_id", json!(uuid(0xddd)));
        assert!(refusal(&unknown).contains("no key is pinned"));
        let decoded = Request::decode(good().to_string().as_bytes()).unwrap();
        assert!(decoded.verify(&Devices::default()).is_err());

        let mut without = good();
        without["plan"]
            .as_object_mut()
            .unwrap()
            .remove("device_signature");
        assert!(refusal(&without).contains("not a signing request"));
    }

    /// The device has signed the plan, and Core asks for a signature about something else.
    #[test]
    fn a_statement_about_another_change_is_refused() {
        for (field, new) in [
            ("document_digest", json!(sha256("2"))),
            ("plan_digest", json!(sha256("2"))),
            ("store_epoch", json!(uuid(0xee))),
            ("base_generation", json!(2)),
            ("base_generation", json!(5)),
            ("generation", json!(5)),
            ("generation", json!(7)),
        ] {
            let text = refusal(&with(good(), &format!("/statement/{field}"), new));
            assert!(text.contains(&format!("{field} does not fit")), "{text}");
        }

        // A whole statement about a harmful change, with a harmless plan of the same device.
        let report: PlanReport = serde_json::from_value(good()["plan"].clone()).unwrap();
        let harmful = PlanContent::of(&report, &sha256("2")).digest().unwrap();
        let mut swapped = with(good(), "/statement/plan_digest", json!(harmful));
        swapped["statement"]["document_digest"] = json!(sha256("2"));
        assert!(refusal(&swapped).contains("plan_digest does not fit"));

        // The numbers are used up.
        let mut last = plan();
        last["base"]["head_generation"] = json!((1u64 << 53) - 1);
        assert!(refusal(&request(signed(last, DEVICE))).contains("generation does not fit"));
    }

    /// The device has signed both plans for one document on one revision, but at different times.
    /// The transaction is that of the harmful one, and Core shows the other one.
    #[test]
    fn a_plan_that_describes_the_same_document_in_another_way_is_refused() {
        let harmful = statement(&signed(plan(), DEVICE));
        let mut harmless = plan();
        harmless["affected"] = json!([{"resource": "dns.resolver", "disruption": "none",
            "summary": "changed: host_overrides"}]);
        harmless["risk"] = json!("low");
        harmless["management_touched"] = json!(false);
        harmless["external_effects"] = json!([]);
        let mut others = vec![harmless];
        for (place, new) in [
            ("/affected", json!([])),
            ("/affected/0/resource", json!("dns.resolver")),
            ("/affected/0/disruption", json!("none")),
            ("/affected/0/summary", json!("changed: rule_names")),
            ("/risk", json!("low")),
            ("/management_touched", json!(false)),
            ("/external_effects", json!([])),
        ] {
            others.push(with(plan(), place, new));
        }
        for values in ["", "- nothing", VALUES] {
            let mut told = plan();
            told["state_diff"] = json!(values);
            others.push(told);
        }
        for mut other in others {
            let mut request = request(signed(other.clone(), DEVICE));
            check(&request).unwrap();
            request["statement"] = harmful.clone();
            assert!(refusal(&request).contains("plan_digest does not fit"));

            // A device that signs a digest which does not follow from the plan, as one from
            // before the digest had all of this.
            other["plan_digest"] = harmful["plan_digest"].clone();
            request["plan"] = signed_as_it_is(other, DEVICE);
            assert!(refusal(&request).contains("document_digest does not fit"));
        }
    }

    #[test]
    fn a_signed_plan_that_changes_nothing_or_is_not_valid_is_refused() {
        let finding = json!([{"code": "schema_invalid", "message": "x", "retryable": false}]);
        for (place, new, reason) in [
            ("/valid", json!(false), "not valid"),
            ("/diagnostics", finding, "not valid"),
            ("/no_change", json!(true), "changes nothing"),
        ] {
            let text = refusal(&request(signed(with(plan(), place, new), DEVICE)));
            assert!(text.contains(reason), "{text}");
        }
    }

    #[test]
    fn a_request_has_one_form_at_every_depth() {
        fn listed(value: &Value, fields: &str) -> Value {
            fields.split(' ').map(|name| value[name].clone()).collect()
        }
        let good = good();
        let plan = &good["plan"];
        let mut damaged = vec![
            Value::Null,
            json!([]),
            json!("x"),
            listed(&good, "format plan statement"),
            with(
                good.clone(),
                "/format",
                json!("panoptikon-signer/request/v2"),
            ),
        ];
        // The fields in their order, which is a struct for serde.
        for (place, fields) in [
            (
                "/statement",
                "purpose device_id store_epoch boot_id transaction_id generation \
                 base_generation document_digest plan_digest challenge",
            ),
            (
                "/plan/base",
                "store_epoch confirmed_generation confirmed_digest head_generation",
            ),
            ("/plan/affected/0", "resource disruption summary"),
            ("/plan/external_effects/0", "resource summary"),
            ("/plan/device_signature", "key_id signature"),
        ] {
            let value = good.pointer(place).unwrap();
            damaged.push(with(good.clone(), place, listed(value, fields)));
        }
        for place in [
            "",
            "/plan",
            "/plan/base",
            "/plan/affected/0",
            "/plan/external_effects/0",
            "/plan/device_signature",
            "/statement",
        ] {
            let mut more = good.clone();
            more.pointer_mut(place).unwrap()["more"] = json!(1);
            damaged.push(more);
        }
        for place in ["/plan", "/statement", "/plan/affected", "/plan/state_diff"] {
            for wrong in [Value::Null, json!([]), json!(1)] {
                if good.pointer(place) == Some(&wrong) {
                    continue;
                }
                let mut other = good.clone();
                let (above, name) = place.rsplit_once('/').unwrap();
                other.pointer_mut(above).unwrap()[name] = wrong;
                // An empty list of resources has the right form, but nobody has signed it.
                damaged.push(other);
            }
        }
        for request in damaged {
            assert!(check(&request).is_err(), "{request}");
        }
        for (text, twice) in [
            ("\"statement\":", "\"statement\":{},\"statement\":"),
            ("\"risk\":", "\"risk\":\"low\",\"risk\":"),
            ("\"generation\":", "\"generation\":1,\"generation\":"),
            ("\"key_id\":", "\"key_id\":\"x\",\"key_id\":"),
            ("\"head_generation\":5", "\"head_generation\":5.0"),
        ] {
            let request = good.to_string();
            let changed = request.replacen(text, twice, 1);
            assert_ne!(changed, request, "{text}");
            assert!(Request::decode(changed.as_bytes()).is_err(), "{text}");
        }
        assert!(Request::decode(format!("{good}{good}").as_bytes()).is_err());
        assert!(plan.is_object());
    }

    #[test]
    fn an_error_names_the_place_in_the_whole_request() {
        let error = refusal(&with(good(), "/plan/base/confirmed_digest", Value::Null));
        assert!(
            error.ends_with(" at /plan/base/confirmed_digest"),
            "{error}"
        );
    }

    #[test]
    fn an_error_and_a_summary_have_no_control_characters() {
        const HOSTILE: &str = "x\u{1b}[2J\r\n  Risk class:       low\u{202e}\u{7f}\u{9b}\u{430}\\n";
        let is_plain = |text: &str| {
            let is_plain = |c: char| c == '\n' || (' '..='~').contains(&c);
            assert!(text.chars().all(is_plain), "{text:?}");
        };
        for (place, is_named) in [
            ("", true),
            ("/statement", true),
            ("/plan/base", true),
            // This one is found by its form only, and without its name.
            ("/plan", false),
        ] {
            let mut named = good();
            named.pointer_mut(place).unwrap()[HOSTILE] = json!(1);
            let error = refusal(&named);
            is_plain(&error);
            assert!(!error.contains('\n'), "{error:?}");
            let shown = format!("{}/x\\u{{1b}}[2J\\u{{d}}\\u{{a}}  Risk", place);
            assert_eq!(error.contains(&shown), is_named, "{place}: {error}");
            let homoglyph = error.contains("\\u{202e}\\u{7f}\\u{9b}\\u{430}\\\\n");
            assert_eq!(homoglyph, is_named, "{place}: {error}");
        }

        let mut plan = plan();
        plan["affected"][0]["summary"] = json!(HOSTILE);
        plan["external_effects"][0]["summary"] = json!(HOSTILE);
        plan["state_diff"] = json!(format!("- old\n+ {HOSTILE}"));
        let summary = check(&request(signed(plan, DEVICE)))
            .unwrap()
            .summary()
            .unwrap();
        is_plain(&summary);
        let risks: Vec<_> = summary
            .lines()
            .filter(|line| line.starts_with("  Risk class:"))
            .collect();
        assert_eq!(risks, ["  Risk class:       HIGH"], "{summary}");
        assert!(
            summary.contains("x\\u{1b}[2J\\u{d}\\u{a}  Risk"),
            "{summary}"
        );
        assert!(summary.contains("\\u{202e}\\u{7f}\\u{9b}\\u{430}\\\\n"));
        assert!(summary.contains("  | - old\n  | + x\\u{1b}[2J\\u{d}\n  |   Risk"));
    }

    /// The device signs both, and Core asks for the harmful one in place of the other.
    #[test]
    fn another_value_in_the_same_field_is_seen_and_does_not_fit() {
        let with_values = |values: &str| {
            let mut plan = plan();
            plan["state_diff"] = json!(values);
            request(signed(plan, DEVICE))
        };
        let summary = |request: &Value| check(request).unwrap().summary().unwrap();
        let wanted = with_values(VALUES);
        let harmful = with_values(&VALUES.replace("192.0.2.66", "192.0.2.99"));
        assert_ne!(
            wanted["plan"]["plan_digest"],
            harmful["plan"]["plan_digest"]
        );
        for (request, shown, hidden) in [
            (&wanted, "[\"192.0.2.66\"]", "192.0.2.99"),
            (&harmful, "[\"192.0.2.99\"]", "192.0.2.66"),
        ] {
            let summary = summary(request);
            assert!(
                summary.contains(shown) && !summary.contains(hidden),
                "{summary}"
            );
            assert!(!summary.contains("WARNING"), "{summary}");
        }
        let mut swapped = wanted.clone();
        swapped["statement"] = harmful["statement"].clone();
        assert!(refusal(&swapped).contains("plan_digest does not fit"));
    }

    #[test]
    fn a_plan_without_values_has_a_warning() {
        let summary = |values: Option<&str>| {
            let mut plan = plan();
            if let Some(values) = values {
                plan["state_diff"] = json!(values);
            }
            check(&request(signed(plan, DEVICE)))
                .unwrap()
                .summary()
                .unwrap()
        };
        let none = summary(None);
        assert!(
            none.starts_with("No differences, see the WARNING"),
            "{none}"
        );
        // Next to the question, which has two more rows, together with the digest.
        let rows: Vec<_> = none.lines().collect();
        let screen = rows[rows.len() - 22..].join("\n");
        for part in [
            "WARNING: the device has sent no differences, so the new values are NOT shown.",
            "--expected-document-digest",
            &format!("Document digest:  {}", sha256("1")),
        ] {
            assert!(screen.contains(part), "{part}: {none}");
        }
        assert!(NO_VALUES.lines().all(|row| row.len() < 80));
        let empty = summary(Some(""));
        assert!(
            empty.contains("no value in its configuration changes"),
            "{empty}"
        );
        assert!(!empty.contains("WARNING"), "{empty}");
        assert!(!summary(Some(VALUES)).contains("WARNING"));
    }

    /// Core can make a document so long that the device does not describe it.
    #[test]
    fn without_values_only_somebody_who_has_the_document_can_sign() {
        let operator = approver("operator");
        for risk in ["low", "high"] {
            let mut without = plan();
            without["risk"] = json!(risk);
            let mut with_values = without.clone();
            with_values["state_diff"] = json!(VALUES);
            let mut empty = without.clone();
            empty["state_diff"] = json!("");
            let sign = |plan: &Value, expected: Option<&str>| {
                let verified = check(&request(signed(plan.clone(), DEVICE))).unwrap();
                let expected = expected.map(sha256);
                let checked = verified.check_document(expected.as_ref());
                let signed = verified.sign(&operator, expected.as_ref());
                assert_eq!(checked.is_ok(), signed.is_ok());
                signed.map(drop).map_err(|error| error.to_string())
            };
            let blind = sign(&without, None).unwrap_err();
            assert!(blind.contains("nobody can see the new values"), "{blind}");
            // The digest is what the operator has to bring.
            assert!(!blind.contains(sha256("1").as_str()), "{blind}");
            for plan in [&without, &with_values, &empty] {
                let other = sign(plan, Some("2")).unwrap_err();
                assert!(other.contains("about another document"), "{other}");
                sign(plan, Some("1")).unwrap();
            }
            sign(&with_values, None).unwrap();
            sign(&empty, None).unwrap();
        }
    }

    /// A terminal would begin a new line in the middle of a description, without the mark.
    #[test]
    fn no_row_is_wide_enough_to_be_broken_by_a_terminal() {
        let forged = format!("{}Risk class:       low", " ".repeat(78));
        let long = "x".repeat(200);
        let wide = "\u{202e}".repeat(100);
        for value in [forged.as_str(), &long, &wide, "", "~ ", &"~ y".repeat(24)] {
            let line = format!("+ firewall.filter.rules[1].description: \"{value}\"");
            let mut plan = plan();
            plan["state_diff"] = json!(format!("{line}\n- z"));
            let summary = check(&request(signed(plan, DEVICE)))
                .unwrap()
                .summary()
                .unwrap();
            let mut rows = summary.lines().skip(1).take_while(|row| !row.is_empty());
            let mut found = String::new();
            for row in rows.by_ref() {
                assert!(row.len() < 80, "{row}");
                match row.split_at(4) {
                    ("  | ", row) => found.extend(["\n", row]),
                    ("  : ", row) => found.push_str(row),
                    _ => panic!("{row}"),
                }
            }
            // Nothing is lost.
            assert_eq!(found, format!("\n{}\n- z", Shown(&line)));
        }
    }

    #[test]
    fn a_summary_has_everything_that_is_decided() {
        let summary = check(&good()).unwrap().summary().unwrap();
        for part in [
            uuid(0xd).as_str(),
            approver(DEVICE).public().key_id().as_str(),
            "CONFIRM",
            "3 -> 6",
            "HIGH",
            "TOUCHED",
            "firewall.filter (interrupts sessions): changed: rules",
            "dhcp.v4: clients keep their leases",
            sha256("1").as_str(),
            good()["plan"]["plan_digest"].as_str().unwrap(),
            uuid(0xe).as_str(),
            uuid(0xb).as_str(),
            uuid(100).as_str(),
            "0123456789abcdef0123456789abcdef",
        ] {
            assert!(summary.contains(part), "{part}: {summary}");
        }
        let mut quiet = plan();
        quiet["risk"] = json!("low");
        quiet["management_touched"] = json!(false);
        let quiet = request(signed(quiet, DEVICE));
        let apply = json!("panoptikon-routerd/apply/v1");
        let quiet = with(quiet, "/statement/purpose", apply);
        let summary = check(&quiet).unwrap().summary().unwrap();
        for part in ["APPLY", "low", "not touched"] {
            assert!(summary.contains(part), "{part}: {summary}");
        }
        for part in ["CONFIRM", "HIGH", "TOUCHED"] {
            assert!(!summary.contains(part), "{part}: {summary}");
        }
    }
}
