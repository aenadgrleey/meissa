//! Generated from `schema/meissa.yaml`.
use crate::{
    Actor, Agent, Dialog, DialogSettings, Interaction, Live, Message, Profile, Reply, Rows,
    Storage, storage,
};
use anyhow::{Result, bail};
use std::path::PathBuf;
use uuid::Uuid;

include!(concat!(env!("OUT_DIR"), "/schema.rs"));
