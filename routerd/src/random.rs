//! Randomness of the system.

use routerd_engine::confirm::ChallengeSource;
use routerd_protocol::common::{Challenge, Uuid};
use routerd_protocol::{ErrorCode, ProtocolError};

/// A new random ID.
pub fn new_uuid() -> Uuid {
    Uuid::new(uuid::Uuid::new_v4().to_string()).expect("the crate formats UUIDs in lowercase")
}

/// Uniform. Only for the time between two attempts to connect.
pub fn jitter() -> u32 {
    getrandom::u32().unwrap_or(u32::MAX)
}

/// A new private key.
pub fn new_seed() -> Result<[u8; 32], getrandom::Error> {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed)?;
    Ok(seed)
}

/// 128 bits for each apply and each confirm.
#[derive(Debug, Clone, Copy, Default)]
pub struct Challenges;

impl ChallengeSource for Challenges {
    fn next(&mut self) -> Result<Challenge, ProtocolError> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)
            .map_err(|_| ProtocolError::new(ErrorCode::Internal, "the system has no randomness"))?;
        Challenge::new(format!("{:032x}", u128::from_be_bytes(bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_challenges_are_well_formed_and_differ() {
        assert_ne!(new_uuid(), new_uuid());
        let next = || Challenges.next().unwrap();
        assert_ne!(next(), next());
    }
}
