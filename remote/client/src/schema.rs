//! Generated from `schema/meissa.yaml`.
use crate::{Actor, Dialog, Live, Message, Rows, Storage, storage};
use anyhow::{Result, bail};
use meissa_core::{Interaction, Reply};
use uuid::Uuid;

include!(concat!(env!("OUT_DIR"), "/schema.rs"));
