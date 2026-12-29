//! coordbot-server: accounts' PCs take locks and exchange messages, one lobby per project.
//! See ARCHITECTURE.md. This is step 1: test accounts only, no sign-in yet.

pub mod access;
pub mod accounts;
pub mod api;
pub mod github;
pub mod limit;
pub mod lobby;
pub mod paths;
pub mod store;
pub mod web;
