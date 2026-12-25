//! MSE/PE (Message Stream Encryption / Protocol Encryption)
//!
//! Implements the BitTorrent MSE handshake with RC4 encryption.
//! Reference: https://wiki.vuze.com/w/Message_Stream_Encryption

pub mod mse;
pub mod rc4;
mod resync;
pub mod stream;
