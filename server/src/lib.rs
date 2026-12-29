//! coordbot-server: accounts' PCs take locks and exchange messages, one lobby per project.
//! See ARCHITECTURE.md. This is step 1: test accounts only, no sign-in yet.

pub mod api;
pub mod lobby;
pub mod paths;
pub mod store;
