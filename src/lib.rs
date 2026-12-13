//! `ecw`: a patient's own records from a medical practice's eClinicalWorks
//! patient portal, for the household medical-records system
//! (health-records/v1).

pub mod app;
pub mod auth;
pub mod check;
pub mod cli;
pub mod fsutil;
pub mod orgs;
pub mod password_guard;
pub mod portal;
pub mod read;
pub mod reauth;
pub mod records;
pub mod session;
pub mod time;
