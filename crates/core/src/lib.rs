//! Pure, IO-free core: pump.fun event decoding, transaction parsing and
//! factory-pattern detection. Everything here is deterministic and fast.
pub mod demo;
pub mod detect;
pub mod events;
pub mod model;
pub mod pubkey;
pub mod tx;

pub use pubkey::Pubkey;
