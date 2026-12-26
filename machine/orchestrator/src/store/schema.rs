//! Generated from `schema/meissa.yaml`.
use anyhow::{Result, bail};
use dialog_events::rows::{Dialog, Key, Message, MessageKind, MessageStatus};
use rusqlite::{Connection, Row};

include!(concat!(env!("OUT_DIR"), "/schema.rs"));
