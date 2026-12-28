// Copyright (c) Lerna Contributors. All Rights Reserved
//! OmegaConf reimplementation in Rust
//!
//! A [`Config`] is a tree of typed nodes built from plain values or YAML. It supports
//! what OmegaConf configs do:
//! - missing values (`???`) and optional nodes
//! - interpolations: `${a.b}`, `${.sibling}`, `"http://${host}:${port}"`
//! - resolvers: `${oc.env:HOME}` and custom ones added with [`register_resolver`]
//! - merging, with the struct and readonly flags
//!
//! Plain values go in and out as [`crate::config::ConfigValue`].

pub mod config;
mod copy;
pub mod errors;
pub mod flags;
pub mod grammar;
mod interpolation;
pub mod merge;
pub mod resolvers;
pub mod schema;
mod text;
pub mod yaml;

pub use config::{Config, NodeId, Resolved, Type, TypeSpec};
pub use errors::{ErrorKind, OmegaConfError, Result};
pub use flags::Flags;
pub use interpolation::split_key;
pub use merge::ListMergeMode;
pub use resolvers::{
    clear_resolver, clear_resolvers, has_resolver, register_resolver, ResolverContext,
};
pub use schema::{
    define_struct, register_enum, register_struct, reserve_struct, EnumDef, EnumRef, Input,
    ObjectType, StructDef, StructRef,
};

/// The MISSING value marker
pub const MISSING: &str = "???";
