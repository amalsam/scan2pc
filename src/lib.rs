//! scan2pc: receive files from a phone's browser over the local network.
//!
//! - [`hub`]: pairing, sessions and transfer state, shared by the window and the link
//! - [`link`]: the embedded listener and the WebSocket conversation with a phone
//! - [`protocol`]: the messages exchanged with the phone page
//! - [`storage`]: safe file names and partial files
//! - [`net`]: which address to put in the QR code
//! - [`settings`]: the remembered receive folder
//! - [`ui`]: the desktop window

pub mod hub;
pub mod link;
pub mod net;
pub mod protocol;
pub mod secret;
pub mod settings;
pub mod storage;
pub mod ui;
