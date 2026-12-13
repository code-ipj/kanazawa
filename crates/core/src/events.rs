//! Decoding of pump.fun Anchor events.
//!
//! Layouts verified against the official IDL
//! (github.com/pump-fun/pump-public-docs/idl/pump.json). Pump emits events via
//! Anchor `emit_cpi!` (self-CPI whose data is `EVENT_IX_TAG ++ disc ++ borsh`);
//! older txs also carry them as base64 `Program data:` logs (`disc ++ borsh`).
//! Both forms are handled. Trailing TradeEvent fields grow over time, so we only
//! decode the stable prefix and ignore the rest (forward compatible).
use crate::Pubkey;

pub const PUMP_PROGRAM: &str = "6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P";
pub const PUMP_AMM_PROGRAM: &str = "pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA";

/// Anchor's `emit_cpi!` instruction tag (sha256("anchor:event")[..8]).
pub const EVENT_IX_TAG: [u8; 8] = [0xe4, 0x45, 0xa5, 0x2e, 0x51, 0xcb, 0x9a, 0x1d];
pub const TRADE_DISC: [u8; 8] = [189, 219, 127, 211, 78, 230, 97, 238];
pub const CREATE_DISC: [u8; 8] = [27, 114, 169, 77, 222, 235, 99, 118];
pub const COMPLETE_DISC: [u8; 8] = [95, 114, 97, 156, 212, 46, 152, 8];

#[derive(Clone, Debug, PartialEq)]
pub struct CreateEv {
    pub name: String,
    pub symbol: String,
    pub uri: String,
    pub mint: Pubkey,
    pub bonding_curve: Pubkey,
    pub user: Pubkey,
    pub creator: Pubkey,
    pub timestamp: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TradeEv {
    pub mint: Pubkey,
    pub sol_amount: u64,
    pub token_amount: u64,
    pub is_buy: bool,
    pub user: Pubkey,
    pub timestamp: i64,
    pub virtual_sol_reserves: u64,
    pub virtual_token_reserves: u64,
    pub real_sol_reserves: u64,
    pub real_token_reserves: u64,
    pub fee: u64,
    pub creator: Pubkey,
    pub creator_fee: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompleteEv {
    pub user: Pubkey,
    pub mint: Pubkey,
    pub bonding_curve: Pubkey,
    pub timestamp: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PumpEvent {
    Create(CreateEv),
    Trade(TradeEv),
    Complete(CompleteEv),
}

struct Rd<'a>(&'a [u8]);
impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn key(&mut self) -> Option<Pubkey> {
        Some(Pubkey(self.take(32)?.try_into().ok()?))
    }
    fn string(&mut self) -> Option<String> {
        let n = u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize;
        if n > 4096 {
            return None;
        }
        Some(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

/// Decode `disc ++ borsh` (no CPI tag).
pub fn decode_event(data: &[u8]) -> Option<PumpEvent> {
    if data.len() < 8 {
        return None;
    }
    let (disc, body) = data.split_at(8);
    let mut r = Rd(body);
    if disc == TRADE_DISC {
        let mint = r.key()?;
        let sol_amount = r.u64()?;
        let token_amount = r.u64()?;
        let is_buy = r.u8()? != 0;
        let user = r.key()?;
        let timestamp = r.i64()?;
        let virtual_sol_reserves = r.u64()?;
        let virtual_token_reserves = r.u64()?;
        let real_sol_reserves = r.u64()?;
        let real_token_reserves = r.u64()?;
        // Optional (always present on current mainnet, absent on very old events).
        let mut fee = 0;
        let mut creator = Pubkey::ZERO;
        let mut creator_fee = 0;
        if r.0.len() >= 32 + 8 + 8 + 32 + 8 + 8 {
            r.key()?; // fee_recipient
            r.u64()?; // fee_basis_points
            fee = r.u64()?;
            creator = r.key()?;
            r.u64()?; // creator_fee_basis_points
            creator_fee = r.u64()?;
        }
        Some(PumpEvent::Trade(TradeEv {
            mint,
            sol_amount,
            token_amount,
            is_buy,
            user,
            timestamp,
            virtual_sol_reserves,
            virtual_token_reserves,
            real_sol_reserves,
            real_token_reserves,
            fee,
            creator,
            creator_fee,
        }))
    } else if disc == CREATE_DISC {
        Some(PumpEvent::Create(CreateEv {
            name: r.string()?,
            symbol: r.string()?,
            uri: r.string()?,
            mint: r.key()?,
            bonding_curve: r.key()?,
            user: r.key()?,
            creator: r.key()?,
            timestamp: r.i64()?,
        }))
    } else if disc == COMPLETE_DISC {
        Some(PumpEvent::Complete(CompleteEv {
            user: r.key()?,
            mint: r.key()?,
            bonding_curve: r.key()?,
            timestamp: r.i64()?,
        }))
    } else {
        None
    }
}

/// Decode self-CPI instruction data (`EVENT_IX_TAG ++ disc ++ borsh`).
pub fn decode_cpi_event(data: &[u8]) -> Option<PumpEvent> {
    data.strip_prefix(&EVENT_IX_TAG[..]).and_then(decode_event)
}

/// Decode a `Program data: <base64>` log line payload.
pub fn decode_log_event(b64: &str) -> Option<PumpEvent> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    decode_event(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn trade_bytes(mint: Pubkey, user: Pubkey, is_buy: bool, sol: u64) -> Vec<u8> {
        let mut v = TRADE_DISC.to_vec();
        v.extend(mint.0);
        v.extend(sol.to_le_bytes());
        v.extend(1000u64.to_le_bytes());
        v.push(is_buy as u8);
        v.extend(user.0);
        v.extend(1_700_000_000i64.to_le_bytes());
        for x in [1u64, 2, 3, 4] {
            v.extend(x.to_le_bytes());
        }
        v.extend([9u8; 32]);
        v.extend(100u64.to_le_bytes());
        v.extend(7u64.to_le_bytes());
        v.extend([8u8; 32]);
        v.extend(30u64.to_le_bytes());
        v.extend(5u64.to_le_bytes());
        v.extend([0u8; 40]); // future fields are ignored
        v
    }

    #[test]
    fn decodes_trade_and_ignores_tail() {
        let (m, u) = (Pubkey([1; 32]), Pubkey([2; 32]));
        let b = trade_bytes(m, u, true, 69_000_000_000);
        let Some(PumpEvent::Trade(t)) = decode_event(&b) else {
            panic!()
        };
        assert_eq!((t.mint, t.user, t.is_buy), (m, u, true));
        assert_eq!((t.sol_amount, t.fee, t.creator_fee), (69_000_000_000, 7, 5));
        assert_eq!(t.creator, Pubkey([8; 32]));
        let mut cpi = EVENT_IX_TAG.to_vec();
        cpi.extend(&b);
        assert!(decode_cpi_event(&cpi).is_some());
        assert!(decode_event(&b[..20]).is_none());
    }

    #[test]
    fn decodes_create() {
        let mut v = CREATE_DISC.to_vec();
        for s in ["Name", "SYM", "https://u"] {
            v.extend((s.len() as u32).to_le_bytes());
            v.extend(s.as_bytes());
        }
        for k in 1u8..=4 {
            v.extend([k; 32]);
        }
        v.extend(42i64.to_le_bytes());
        let Some(PumpEvent::Create(c)) = decode_event(&v) else {
            panic!()
        };
        assert_eq!((c.name.as_str(), c.symbol.as_str()), ("Name", "SYM"));
        assert_eq!(c.creator, Pubkey([4; 32]));
        assert_eq!(c.timestamp, 42);
    }
}
