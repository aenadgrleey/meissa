//! Generated from `schema/meissa.yaml`.
use anyhow::Result;
use dialog_events::rows::Dialog;
use rusqlite::Connection;

include!(concat!(env!("OUT_DIR"), "/schema.rs"));
