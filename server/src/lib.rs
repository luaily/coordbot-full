//! coordbot-server: accounts' PCs take locks and exchange messages, one lobby per project.
//! People sign in with GitHub and see it all on the website. See ARCHITECTURE.md.

pub mod access;
pub mod accounts;
pub mod api;
pub mod backup;
pub mod dashboard;
pub mod discord;
mod docs;
pub mod github;
pub mod limit;
pub mod lobby;
pub mod paths;
pub mod pictures;
pub mod signing;
pub mod store;
pub mod views;
pub mod web;
