//! Frames in each direction and the closed list of operations.
//!
//! This is the JSON object inside a frame. [`framing`](crate::framing) adds the length
//! prefix and [`session`](crate::session) decides when a frame is valid.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::common::{
    Actor, ErrorCode, FrameLimit, Generation, ProbeTarget, ProtocolError, RequestId, ResourceKind,
    SpkiPin, Text, Uuid, MAX_SAFE_INTEGER,
};
use crate::decode::{parse, present, unique, Wire};
use crate::handshake::{Close, Grant, Hello, HelloAck, Ready};
use crate::telemetry::{Ack, Credit, Event, Samples, SubscribeParams, MAX_TELEMETRY_FRAME_BYTES};
use crate::transaction::{
    ConfigApply, ConfigConfirm, ConfigPlan, ConfigRevert, ConfigStage, TransactionRef,
};

/// Payload of `ping` and `pong`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ping {
    pub nonce: u64,
}

impl Wire for Ping {
    fn validate(&self) -> Result<(), ProtocolError> {
        if self.nonce > MAX_SAFE_INTEGER {
            return Err(ProtocolError::at(
                ErrorCode::SchemaInvalid,
                "/nonce",
                "integer out of range",
            ));
        }
        Ok(())
    }
}

/// A request whose operation has not been looked at yet.
///
/// Decoding stops here first, so that a refused operation can be answered under its
/// `id` and does not end the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestEnvelope {
    pub id: RequestId,
    pub op: String,
    pub params: Map<String, Value>,
}

impl Wire for RequestEnvelope {}

impl RequestEnvelope {
    pub fn into_request(self) -> Result<Request, ProtocolError> {
        Ok(Request {
            id: self.id,
            operation: Operation::from_parts(&self.op, Value::Object(self.params))
                .map_err(|e| e.within("/params"))?,
        })
    }
}

/// A checked request from Core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: RequestId,
    pub operation: Operation,
}

impl Request {
    pub fn to_envelope(&self) -> Result<RequestEnvelope, ProtocolError> {
        Ok(RequestEnvelope {
            id: self.id,
            op: self.operation.name().to_owned(),
            params: self.operation.params()?,
        })
    }
}

fn to_map(params: &impl Serialize) -> Result<Map<String, Value>, ProtocolError> {
    match serde_json::to_value(params) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(ProtocolError::new(
            ErrorCode::Internal,
            "value does not encode as a JSON object",
        )),
    }
}

macro_rules! is_local_only {
    () => {
        false
    };
    (LocalOnly) => {
        true
    };
}

macro_rules! operations {
    ($(
        $(#[$meta:meta])*
        $variant:ident($params:ty) = $name:literal, $grant:ident $(, $local:ident)?;
    )*) => {
        /// Everything a peer can ask for. There is no raw, debug or passthrough entry.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum Operation {
            $($(#[$meta])* $variant($params),)*
        }

        impl Operation {
            pub const NAMES: &'static [&'static str] = &[$($name,)*];

            pub fn name(&self) -> &'static str {
                match self {
                    $(Self::$variant(_) => $name,)*
                }
            }

            pub fn required_grant(&self) -> Grant {
                match self {
                    $(Self::$variant(_) => Grant::$grant,)*
                }
            }

            /// Whether only the local administrator can ask for it. Then no grant is enough for
            /// Core.
            pub fn is_local_only(&self) -> bool {
                match self {
                    $(Self::$variant(_) => is_local_only!($($local)?),)*
                }
            }

            fn from_parts(name: &str, params: Value) -> Result<Self, ProtocolError> {
                match name {
                    $($name => <$params>::from_value(params).map(Self::$variant),)*
                    _ => Err(ProtocolError::new(
                        ErrorCode::OperationUnsupported,
                        "the operation does not exist",
                    )),
                }
            }

            fn params(&self) -> Result<Map<String, Value>, ProtocolError> {
                match self {
                    $(Self::$variant(params) => to_map(params),)*
                }
            }
        }
    };
}

operations! {
    CapabilitiesGet(NoParams) = "capabilities.get", Observe;
    StatusGet(NoParams) = "status.get", Observe;
    StateObserve(ObserveParams) = "state.observe", Observe;
    GenerationGet(GenerationRef) = "generation.get", Observe;
    GenerationList(GenerationListParams) = "generation.list", Observe;
    LogsRead(LogsReadParams) = "logs.read", Observe;
    ConfigPlan(ConfigPlan) = "config.plan", Plan;
    TxStage(ConfigStage) = "tx.stage", Change;
    TxApply(ConfigApply) = "tx.apply", Change;
    TxGet(TransactionRef) = "tx.get", Observe;
    TxConfirm(ConfigConfirm) = "tx.confirm", Decide;
    TxRevert(ConfigRevert) = "tx.revert", Decide;
    /// Core gets `grant_missing`, whatever its grants are.
    ExposureReset(NoParams) = "exposure.reset", Decide, LocalOnly;
    ActionRun(ActionParams) = "action.run", Action;
    TelemetrySubscribe(SubscribeParams) = "telemetry.subscribe", Observe;
    IdentityCorePin(CorePinParams) = "identity.core_pin", Identity;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoParams {}

impl Wire for NoParams {}

/// Parameters of `state.observe`. Without `resources` every readable one is read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserveParams {
    #[serde(
        default,
        deserialize_with = "unique",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub resources: Vec<ResourceKind>,
}

impl Wire for ObserveParams {}

/// Parameters of `generation.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerationRef {
    pub generation: Generation,
}

impl Wire for GenerationRef {}

bounded_int!(
    /// Page size of `generation.list`.
    PageSize, u16, 1, 100
);

/// Parameters of `generation.list`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerationListParams {
    /// Only generations below this one.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub before: Option<Generation>,
    pub limit: PageSize,
}

impl Wire for GenerationListParams {}

/// Logical service. routerd maps it to a unit, and the mapping is not readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogicalService {
    Dns,
    Dhcp,
    Ntp,
    Wan,
}

bounded_int!(
    /// Line limit of `logs.read`.
    LogLines, u16, 1, 1000
);

/// Parameters of `logs.read`. There is no unit, path or match expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogsReadParams {
    pub service: LogicalService,
    pub lines: LogLines,
}

impl Wire for LogsReadParams {}

/// Parameters of `action.run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionParams {
    /// Idempotency key.
    pub action_id: Uuid,
    pub actor: Actor,
    pub action: Action,
}

impl Wire for ActionParams {}

/// No variant touches the firewall, which changes only in a transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    ServiceRestart {
        service: LogicalService,
    },
    /// Braces, because serde accepts unknown fields next to a unit variant.
    DdnsUpdate {},
    Probe {
        probe: ProbeKind,
        target: ProbeTarget,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    Ping,
    Traceroute,
    Dns,
}

/// Parameters of `identity.core_pin`: the key Core will use next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorePinParams {
    pub next_pin: SpkiPin,
}

impl Wire for CorePinParams {}

fn check_outcome(result: bool, error: bool) -> Result<(), ProtocolError> {
    if result != error {
        return Ok(());
    }
    Err(ProtocolError::new(
        ErrorCode::SchemaInvalid,
        "a response has either result or error",
    ))
}

/// Answer of routerd. The request with the same `id` tells the type of `result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub id: RequestId,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub result: Option<Map<String, Value>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub error: Option<ProtocolError>,
}

impl Wire for Response {
    fn validate(&self) -> Result<(), ProtocolError> {
        check_outcome(self.result.is_some(), self.error.is_some())
    }
}

impl Response {
    pub fn ok(id: RequestId, result: &impl Serialize) -> Result<Self, ProtocolError> {
        Ok(Self {
            id,
            result: Some(to_map(result)?),
            error: None,
        })
    }

    pub fn failed(id: RequestId, error: ProtocolError) -> Self {
        Self {
            id,
            result: None,
            error: Some(error),
        }
    }

    /// Decode the result, or return the error the device sent.
    pub fn into_result<T: Wire>(self) -> Result<T, ProtocolError> {
        match (self.result, self.error) {
            (_, Some(error)) => Err(error),
            (Some(result), None) => T::from_value(Value::Object(result)),
            (None, None) => Err(ProtocolError::new(
                ErrorCode::SchemaInvalid,
                "the response is empty",
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenewOp {
    #[serde(rename = "identity.renew")]
    IdentityRenew,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewParams {
    pub csr_pem: Text<8192>,
}

/// The only request that routerd sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewRequest {
    pub id: RequestId,
    pub op: RenewOp,
    pub params: RenewParams,
}

impl Wire for RenewRequest {
    fn precheck(value: &Value) -> Result<(), ProtocolError> {
        match value.get("op").and_then(Value::as_str) {
            Some(op) if op != "identity.renew" => Err(ProtocolError::new(
                ErrorCode::OperationUnsupported,
                "Core serves only identity.renew",
            )),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewResult {
    pub certificate_chain_pem: Text<32_768>,
}

/// Core's answer to a [`RenewRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewResponse {
    pub id: RequestId,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub result: Option<RenewResult>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub error: Option<ProtocolError>,
}

impl Wire for RenewResponse {
    fn validate(&self) -> Result<(), ProtocolError> {
        check_outcome(self.result.is_some(), self.error.is_some())
    }
}

/// Split a frame into its `kind` and the rest.
fn open(bytes: &[u8], limit: FrameLimit) -> Result<(String, Value), ProtocolError> {
    let bad = |message: &str| ProtocolError::new(ErrorCode::BadFrame, message);
    if bytes.len() > limit.get() as usize {
        return Err(bad("the frame is longer than the limit"));
    }
    let Value::Object(mut fields) = parse(bytes)? else {
        return Err(bad("a frame is a JSON object"));
    };
    match fields.remove("kind") {
        Some(Value::String(kind)) => Ok((kind, Value::Object(fields))),
        _ => Err(bad("a frame needs a kind")),
    }
}

fn unknown_kind<T>() -> Result<T, ProtocolError> {
    Err(ProtocolError::new(
        ErrorCode::BadFrame,
        "this side does not send frames of that kind",
    ))
}

fn encode(frame: &impl Serialize, limit: usize) -> Result<Vec<u8>, ProtocolError> {
    let bytes = serde_json::to_vec(frame)
        .map_err(|_| ProtocolError::new(ErrorCode::Internal, "the frame does not encode"))?;
    if bytes.len() > limit {
        return Err(ProtocolError::new(
            ErrorCode::TooLarge,
            "the frame is longer than the limit",
        ));
    }
    Ok(bytes)
}

/// Frames that Core sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CoreFrame {
    #[serde(rename = "welcome")]
    HelloAck(HelloAck),
    Request(RequestEnvelope),
    Response(RenewResponse),
    Ack(Ack),
    Credit(Credit),
    Ping(Ping),
    Pong(Ping),
    Close(Close),
}

impl CoreFrame {
    pub fn decode(bytes: &[u8], limit: FrameLimit) -> Result<Self, ProtocolError> {
        let (kind, body) = open(bytes, limit)?;
        match kind.as_str() {
            "welcome" => HelloAck::from_value(body).map(Self::HelloAck),
            "request" => RequestEnvelope::from_value(body).map(Self::Request),
            "response" => RenewResponse::from_value(body).map(Self::Response),
            "ack" => Ack::from_value(body).map(Self::Ack),
            "credit" => Credit::from_value(body).map(Self::Credit),
            "ping" => Ping::from_value(body).map(Self::Ping),
            "pong" => Ping::from_value(body).map(Self::Pong),
            "close" => Close::from_value(body).map(Self::Close),
            _ => unknown_kind(),
        }
    }

    pub fn encode(&self, limit: FrameLimit) -> Result<Vec<u8>, ProtocolError> {
        encode(self, limit.get() as usize)
    }
}

/// Frames that routerd sends.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RouterdFrame {
    Hello(Hello),
    Ready(Box<Ready>),
    Response(Response),
    Request(RenewRequest),
    Event(Event),
    Samples(Samples),
    Ping(Ping),
    Pong(Ping),
    Close(Close),
}

impl RouterdFrame {
    pub fn decode(bytes: &[u8], limit: FrameLimit) -> Result<Self, ProtocolError> {
        let (kind, body) = open(bytes, limit)?;
        match kind.as_str() {
            "hello" => Hello::from_value(body).map(Self::Hello),
            "ready" => Ready::from_value(body).map(|r| Self::Ready(Box::new(r))),
            "response" => Response::from_value(body).map(Self::Response),
            "request" => RenewRequest::from_value(body).map(Self::Request),
            "event" => Event::from_value(body).map(Self::Event),
            "samples" => Samples::from_value(body).map(Self::Samples),
            "ping" => Ping::from_value(body).map(Self::Ping),
            "pong" => Ping::from_value(body).map(Self::Pong),
            "close" => Close::from_value(body).map(Self::Close),
            _ => unknown_kind(),
        }
    }

    /// Whether the frame uses telemetry credit.
    pub fn needs_credit(&self) -> bool {
        matches!(self, Self::Event(_) | Self::Samples(_))
    }

    pub fn encode(&self, limit: FrameLimit) -> Result<Vec<u8>, ProtocolError> {
        let limit = limit.get() as usize;
        encode(
            self,
            if self.needs_credit() {
                limit.min(MAX_TELEMETRY_FRAME_BYTES)
            } else {
                limit
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_limit_applies_before_parsing() {
        let long = vec![b' '; FrameLimit::MIN.get() as usize + 1];
        let e = CoreFrame::decode(&long, FrameLimit::MIN).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadFrame);
        assert!(e.message.contains("limit"));
    }

    #[test]
    fn oversized_telemetry_is_not_encoded() {
        let event = |size: usize| {
            RouterdFrame::decode(
                format!(
                    r#"{{"kind":"event","stream_id":"00000000-0000-4000-8000-000000000001","seq":1,
                    "type":"link.state","at":{{"boot_id":"00000000-0000-4000-8000-000000000002",
                    "boot_ms":1}},"data":{{"text":"{}"}}}}"#,
                    "a".repeat(size)
                )
                .as_bytes(),
                FrameLimit::MAX,
            )
            .unwrap()
        };
        assert!(event(1).encode(FrameLimit::MAX).is_ok());
        let e = event(MAX_TELEMETRY_FRAME_BYTES)
            .encode(FrameLimit::MAX)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::TooLarge);
    }

    #[test]
    fn no_operation_offers_raw_access() {
        for name in ["exec", "shell.run", "nft.raw", "debug", "", "TX.APPLY"] {
            let e = Operation::from_parts(name, Value::Object(Map::new())).unwrap_err();
            assert_eq!(e.code, ErrorCode::OperationUnsupported, "{name}");
        }
        assert_eq!(Operation::NAMES.len(), 16);
    }

    #[test]
    fn only_the_reset_is_for_the_local_administrator_alone() {
        let empty = || Value::Object(Map::new());
        let reset = Operation::from_parts("exposure.reset", empty()).unwrap();
        assert!(reset.is_local_only());
        assert_eq!(reset.required_grant(), Grant::Decide);
        let status = Operation::from_parts("status.get", empty()).unwrap();
        assert!(!status.is_local_only());
    }

    #[test]
    fn responses_carry_the_device_error() {
        let id = RequestId::MIN;
        let sent = ProtocolError::new(ErrorCode::Busy, "later");
        let e = Response::failed(id, sent.clone())
            .into_result::<NoParams>()
            .unwrap_err();
        assert_eq!(e, sent);
        let ok = Response::ok(id, &NoParams {}).unwrap();
        assert_eq!(ok.into_result::<NoParams>(), Ok(NoParams {}));
    }
}
