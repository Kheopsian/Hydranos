//! MSE/PE (Message Stream Encryption / Protocol Encryption)
//!
//! Implements the BitTorrent MSE handshake with RC4 encryption.
//! Reference: https://wiki.vuze.com/w/Message_Stream_Encryption

mod dh768;
pub mod mse;
pub mod rc4;
pub(crate) mod resync;
pub mod stream;
