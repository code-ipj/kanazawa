use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{fmt, str::FromStr};

/// 32-byte Solana address. `Copy` + cheap hashing; base58 only at the edges.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Default)]
pub struct Pubkey(pub [u8; 32]);

#[derive(Debug, thiserror::Error)]
#[error("invalid pubkey: {0}")]
pub struct PubkeyError(pub String);

impl Pubkey {
    pub const ZERO: Pubkey = Pubkey([0; 32]);
    pub fn to_b58(&self) -> String {
        bs58::encode(self.0).into_string()
    }
    pub fn short(&self) -> String {
        let s = self.to_b58();
        format!("{}…{}", &s[..4], &s[s.len() - 4..])
    }
}
impl fmt::Display for Pubkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_b58())
    }
}
impl fmt::Debug for Pubkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pubkey({})", self.to_b58())
    }
}
impl FromStr for Pubkey {
    type Err = PubkeyError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut out = [0u8; 32];
        let n = bs58::decode(s)
            .onto(&mut out)
            .map_err(|e| PubkeyError(format!("{s}: {e}")))?;
        if n != 32 {
            return Err(PubkeyError(format!("{s}: expected 32 bytes, got {n}")));
        }
        Ok(Pubkey(out))
    }
}
impl Serialize for Pubkey {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_b58())
    }
}
impl<'de> Deserialize<'de> for Pubkey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}
