//! Shared project file helpers for all Rust generators.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use heck::ToKebabCase as _;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::file_spec::FileSpec;

use super::config::{RustGeneratorConfig, RustMapType, WorkspaceDepsMode};
use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::IrInfo;

/// Orthogonal generated crate layout derived from `[http]`, `[websocket]`, and
/// `[messagepack]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::generators::rust) struct CrateLayout {
    /// The dictionary implementation used by the emitted models and codecs.
    pub(in crate::generators::rust) map_type: RustMapType,
    pub(in crate::generators::rust) http: bool,
    pub(in crate::generators::rust) websocket: bool,
    pub(in crate::generators::rust) websocket_json: bool,
    pub(in crate::generators::rust) messagepack: bool,
    pub(super) nullable: bool,
    pub(super) deserialize_optional: bool,
    pub(in crate::generators::rust) serde_runtime: bool,
    pub(in crate::generators::rust) pure_number_replay: bool,
    pub(in crate::generators::rust) needs_serde_repr: bool,
    pub(in crate::generators::rust) needs_serde_json_in_models: bool,
}

impl CrateLayout {
    /// Client and authentication modules require a transport; model types do not.
    pub(in crate::generators::rust) fn needs_runtime(self) -> bool {
        self.http || self.websocket
    }

    pub(super) fn has_runtime_module(self) -> bool {
        self.needs_runtime() || self.nullable || self.deserialize_optional
    }

    fn needs_serde_json(self) -> bool {
        self.http || self.websocket_json || self.needs_serde_json_in_models
    }
}

/// Resolve the crate name once for both the manifest and the SDK error type.
pub(in crate::generators::rust) fn crate_name<'a>(
    config: &'a RustGeneratorConfig,
    info: &IrInfo,
) -> Cow<'a, str> {
    match &config.crate_name {
        Some(name) => Cow::Borrowed(name),
        None => Cow::Owned(info.title.to_kebab_case()),
    }
}

/// Render the standard file header comment block.
pub fn render_file_header(info: &IrInfo) -> String {
    format!(
        "// @generated\n{}",
        crate::generators::line_comment_header(info)
    )
}

/// Expose one SDK-specific error even for standalone codec exports.
pub(in crate::generators::rust) fn crate_lib_file(
    header: &str,
    layout: CrateLayout,
    errors: &super::runtime::SdkError<'_>,
) -> Result<FileInfo, GeneratorError> {
    let has_apis = layout.http;
    let has_runtime = layout.has_runtime_module();
    let has_serde_runtime = layout.serde_runtime;
    let has_messagepack = layout.messagepack;
    let has_websocket = layout.websocket;
    let render = || -> Result<String, SigilStitchError> {
        FileSpec::builder("lib.rs")
            .add_code(sigil_quote!(Rust {
                #![allow(clippy::all)]
                mod error;
                pub use error::$N(errors.name.as_str());
                $if(errors.api.is_some()) {
                    pub use error::{ErrorBody, HttpFailure};
                }

                $if(has_apis) {
                    pub mod apis;
                }
                pub mod models;
                $if(has_runtime) {
                    pub mod runtime;
                }
                $if(has_serde_runtime) {
                    mod serde_runtime;
                }
                $if(has_messagepack) {
                    pub mod messagepack;
                    mod messagepack_runtime;
                }
                $if(has_websocket) {
                    pub mod websocket;
                    mod websocket_runtime;
                }
            })?)
            .build()?
            .render(100)
    };
    let body = render()
        .map_err(|source| GeneratorError::emission(ArtifactKind::Project, "crate root", source))?;
    Ok(FileInfo::project(
        "src/lib.rs".into(),
        with_header(header, &body),
    ))
}

/// Append one dependency entry to a generated `Cargo.toml` buffer according to
/// the active `WorkspaceDepsMode`.
pub(in crate::generators::rust) fn push_dep(
    content: &mut String,
    mode: &WorkspaceDepsMode,
    name: &str,
    explicit_spec: &str,
    workspace_version_spec: Option<&str>,
) {
    match mode {
        WorkspaceDepsMode::Full => {
            let _ = writeln!(content, "{name}.workspace = true");
        }
        WorkspaceDepsMode::WorkspaceVersion => match workspace_version_spec {
            Some(spec) => {
                let _ = writeln!(content, "{name} = {spec}");
            }
            None => {
                let _ = writeln!(content, "{name}.workspace = true");
            }
        },
        WorkspaceDepsMode::Explicit => {
            let _ = writeln!(content, "{name} = {explicit_spec}");
        }
    }
}

/// Consume overrides for dependencies emitted here. The manifest tail merges
/// the remaining entries with optional crates after the transport dependencies.
pub(in crate::generators::rust) fn append_model_deps(
    content: &mut String,
    mode: &WorkspaceDepsMode,
    config: &RustGeneratorConfig,
    layout: CrateLayout,
) -> Result<BTreeMap<String, String>, GeneratorError> {
    let mut deps = if let Some(extra) = &config.extra_derives {
        extra.warn_missing_dependencies();
        extra.all_dependencies()
    } else {
        BTreeMap::new()
    };
    if let Some(spec) = deps.remove("serde") {
        push_feature_dep(content, mode, "serde", &spec, &["derive"])?;
    } else {
        push_dep(
            content,
            mode,
            "serde",
            r#"{ version = "1", features = ["derive"] }"#,
            Some(r#"{ workspace = true, features = ["derive"] }"#),
        );
    }
    if config.map_type != RustMapType::IndexMap && layout.needs_serde_json() {
        let spec = deps.remove("serde_json");
        push_dep(
            content,
            mode,
            "serde_json",
            spec.as_deref().unwrap_or(r#""1""#),
            None,
        );
    }
    Ok(deps)
}

/// Both async backends upgrade an existing HTTP connection rather than opening
/// one with tokio-tungstenite. The workspace root controls inherited defaults.
pub(in crate::generators::rust) fn append_async_websocket_deps(
    content: &mut String,
    mode: &WorkspaceDepsMode,
) {
    push_dep(
        content,
        mode,
        "tokio-tungstenite",
        r#"{ version = "0.29", default-features = false, features = ["handshake"] }"#,
        Some(r#"{ workspace = true, features = ["handshake"] }"#),
    );
    push_dep(
        content,
        mode,
        "futures-util",
        r#"{ version = "0.3", default-features = false, features = ["sink"] }"#,
        Some(r#"{ workspace = true, features = ["sink"] }"#),
    );
}

/// Render the `[package]` section and `[dependencies]` header of a generated
/// `Cargo.toml`.
pub(in crate::generators::rust) fn cargo_package_header(
    crate_name: &str,
    info: &IrInfo,
    config: &RustGeneratorConfig,
    layout: CrateLayout,
) -> String {
    let default_desc = if layout.needs_runtime() {
        "Generated Rust SDK."
    } else if layout.messagepack {
        "Generated Rust MessagePack models."
    } else {
        "Generated Rust models."
    };
    let description = info
        .description
        .as_deref()
        .unwrap_or(default_desc)
        .lines()
        .next()
        .unwrap_or(default_desc)
        .replace('"', r#"\""#);
    if config.workspace_mode.unwrap_or(false) {
        format!(
            r#"[package]
name = "{crate_name}"
version.workspace = true
edition.workspace = true
description = "{description}"

[dependencies]
"#,
        )
    } else {
        format!(
            r#"[package]
name = "{crate_name}"
version = "0.1.0"
edition = "2024"
description = "{description}"

[dependencies]
"#,
        )
    }
}

/// Resolve optional model dependencies together with `extra_derives` so a
/// user-supplied spec gets the required features rather than a duplicate key.
pub(in crate::generators::rust) fn append_common_manifest_tail(
    content: &mut String,
    config: &RustGeneratorConfig,
    deps_mode: &WorkspaceDepsMode,
    layout: CrateLayout,
    mut deps: BTreeMap<String, String>,
) -> Result<(), GeneratorError> {
    if layout.map_type == RustMapType::IndexMap {
        let spec = deps.remove("indexmap");
        push_feature_dep(
            content,
            deps_mode,
            "indexmap",
            spec.as_deref().unwrap_or(r#""2""#),
            // The two-parameter IndexMap type and its default hasher require
            // std even if the workspace disabled indexmap's default features.
            &["serde", "std"],
        )?;
    }
    // Raw JSON may need ordered keys even when there are no typed dictionaries.
    if config.map_type == RustMapType::IndexMap && layout.needs_serde_json() {
        let spec = deps.remove("serde_json");
        push_feature_dep(
            content,
            deps_mode,
            "serde_json",
            // Map::shift_remove preserves the order of projected tag payloads.
            spec.as_deref().unwrap_or(r#""1.0.113""#),
            &["preserve_order"],
        )?;
    }
    let utoipa = config.utoipa.as_ref().filter(|cfg| cfg.enabled);
    let extra_utoipa = deps.remove("utoipa");
    for (name, spec) in deps {
        push_dep(content, deps_mode, &name, &spec, None);
    }

    // utoipa gates its IndexMap schema implementation and macro support on
    // the `indexmap` feature, both for native integration and extra derives.
    if let Some(spec) = utoipa
        .and_then(|cfg| cfg.dependency.as_deref())
        .or(extra_utoipa.as_deref())
        .or(utoipa.map(|_| r#""*""#))
    {
        match layout.map_type {
            RustMapType::HashMap | RustMapType::BTreeMap => {
                push_dep(content, deps_mode, "utoipa", spec, None)
            }
            RustMapType::IndexMap => {
                push_feature_dep(content, deps_mode, "utoipa", spec, &["indexmap"])?
            }
        }
    }

    if config.workspace_mode.unwrap_or(false) {
        content.push_str("\n[lints]\nworkspace = true\n");
    }
    Ok(())
}

/// Merge required features into an explicit version or inline table. The
/// workspace modes inherit the version or delegate the entire dependency.
fn push_feature_dep(
    content: &mut String,
    mode: &WorkspaceDepsMode,
    name: &str,
    spec: &str,
    required: &[&str],
) -> Result<(), GeneratorError> {
    if *mode == WorkspaceDepsMode::Full {
        push_dep(content, mode, name, spec, None);
        return Ok(());
    }
    let invalid = |reason: &str| GeneratorError::Invalid {
        artifact: ArtifactKind::Project,
        name: format!("{name} dependency"),
        reason: reason.into(),
    };
    let value = spec
        .trim()
        .parse::<toml::Value>()
        .map_err(|err| invalid(&err.to_string()))?;
    let mut table = match value {
        version @ toml::Value::String(_) => toml::Table::from_iter([("version".into(), version)]),
        toml::Value::Table(table) => table,
        toml::Value::Integer(_)
        | toml::Value::Float(_)
        | toml::Value::Boolean(_)
        | toml::Value::Datetime(_)
        | toml::Value::Array(_) => {
            return Err(invalid("expected a quoted version or a TOML inline table"));
        }
    };
    if *mode == WorkspaceDepsMode::WorkspaceVersion {
        table.retain(|key, _| key == "features");
        table.insert("workspace".into(), true.into());
    }
    let features = table
        .entry("features")
        .or_insert_with(|| toml::Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| invalid("expected an array of features"))?;
    for &feature in required {
        if !features.iter().any(|item| item.as_str() == Some(feature)) {
            features.push(toml::Value::from(feature));
        }
    }
    let spec = toml::Value::Table(table).to_string();
    push_dep(content, mode, name, &spec, Some(&spec));
    Ok(())
}

/// Generate `README.md` from IR info.
pub fn readme_file(info: &IrInfo) -> FileInfo {
    let title = &info.title;
    let version = &info.version;
    let description = info
        .description
        .clone()
        .unwrap_or_else(|| "Generated Rust SDK.".to_string());
    let crate_name = info.title.to_kebab_case();
    let content = format!(
        "# {title}\n\n{description}\n\nVersion: `{version}`\n\nGenerated by [openapi-nexus](https://github.com/rust-codegen-group/openapi-nexus) for `{crate_name}`.\n"
    );
    FileInfo::readme("README.md".to_string(), content)
}

/// Empty indices contain only the banner, without its body separator.
pub(super) fn module_index(header: &str, entries: &[String]) -> Result<String, SigilStitchError> {
    if entries.is_empty() {
        let mut banner = header.to_owned();
        if banner.ends_with("\n\n") {
            banner.pop();
        }
        return Ok(banner);
    }
    let exports = sigil_quote!(Rust {
        $for(entry in entries) {
            mod $N(entry);
            pub use $N(entry)::*;
        }
    })?
    .render_standalone(&Rust::new(), 100)?;
    Ok(with_header(header, &exports))
}

/// Prepend the file header to a body string.
pub fn with_header(header: &str, body: &str) -> String {
    let mut out = String::with_capacity(header.len() + body.len());
    out.push_str(header);
    out.push_str(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_header_separates_only_nonempty_exports() {
        let header = "// SDK\n\n";
        assert_eq!(module_index(header, &[]).unwrap(), "// SDK\n");
        assert_eq!(module_index("", &[]).unwrap(), "");
        assert_eq!(
            module_index(header, &["pets".into()]).unwrap(),
            "// SDK\n\nmod pets;\npub use pets::*;\n"
        );
    }

    const ORDERED_HTTP: CrateLayout = CrateLayout {
        map_type: RustMapType::IndexMap,
        http: true,
        websocket: false,
        websocket_json: false,
        messagepack: false,
        nullable: false,
        deserialize_optional: false,
        serde_runtime: false,
        pure_number_replay: false,
        needs_serde_repr: false,
        needs_serde_json_in_models: false,
    };

    #[test]
    fn ordered_utoipa_dependency_preserves_custom_features_and_sources() {
        for features in [r#"["chrono"]"#, r#"["chrono", "indexmap"]"#] {
            let mut content = String::new();
            let spec = format!(r#"{{ path = "../utoipa", features = {features} }}"#);
            push_feature_dep(
                &mut content,
                &WorkspaceDepsMode::Explicit,
                "utoipa",
                &spec,
                &["indexmap"],
            )
            .unwrap();
            let deps: toml::Table = toml::from_str(&content).unwrap();
            assert_eq!(deps["utoipa"]["path"].as_str(), Some("../utoipa"));
            assert_eq!(
                deps["utoipa"]["features"],
                toml::Value::from(vec!["chrono", "indexmap"])
            );
        }
    }

    #[test]
    fn ordered_model_dependencies_merge_extra_derives_without_duplicate_keys() {
        let config = toml::from_str(
            r#"
            map_type = "indexmap"
            [extra_derives.structs.dependencies]
            indexmap = '{ version = "2.9", features = ["std"] }'
            serde_json = '{ version = "1", features = ["arbitrary_precision"] }'
            utoipa = '"6"'
            [utoipa]
            enabled = true
        "#,
        )
        .unwrap();
        let mut content = String::new();
        let extra = append_model_deps(
            &mut content,
            &WorkspaceDepsMode::Explicit,
            &config,
            ORDERED_HTTP,
        )
        .unwrap();
        append_common_manifest_tail(
            &mut content,
            &config,
            &WorkspaceDepsMode::Explicit,
            ORDERED_HTTP,
            extra,
        )
        .unwrap();
        let deps: toml::Table = toml::from_str(&content).unwrap();
        assert_eq!(deps["indexmap"]["version"].as_str(), Some("2.9"));
        assert_eq!(
            deps["indexmap"]["features"],
            toml::Value::from(vec!["std", "serde"])
        );
        assert_eq!(
            deps["serde_json"]["features"],
            toml::Value::from(vec!["arbitrary_precision", "preserve_order"])
        );
        assert_eq!(deps["utoipa"]["version"].as_str(), Some("6"));
        assert_eq!(
            deps["utoipa"]["features"],
            toml::Value::from(vec!["indexmap"])
        );
    }

    #[test]
    fn ordered_dependencies_keep_custom_features_when_inheriting_versions() {
        let mut content = String::new();
        push_feature_dep(
            &mut content,
            &WorkspaceDepsMode::WorkspaceVersion,
            "indexmap",
            r#"{ version = "2", default-features = false, features = ["rayon", "serde"] }"#,
            &["serde", "std"],
        )
        .unwrap();
        let deps: toml::Table = toml::from_str(&content).unwrap();
        let dep = deps["indexmap"].as_table().unwrap();
        assert_eq!(
            dep["features"],
            toml::Value::from(vec!["rayon", "serde", "std"])
        );
        assert_eq!(dep["workspace"].as_bool(), Some(true));
        assert!(!dep.contains_key("version"));
        assert!(!dep.contains_key("default-features"));
    }

    #[test]
    fn ordered_model_workspace_features_follow_the_dependency_mode() {
        let config = toml::from_str("map_type = 'indexmap'\nutoipa.enabled = true").unwrap();
        for mode in [WorkspaceDepsMode::Full, WorkspaceDepsMode::WorkspaceVersion] {
            let mut content = String::new();
            let extra = append_model_deps(&mut content, &mode, &config, ORDERED_HTTP).unwrap();
            append_common_manifest_tail(&mut content, &config, &mode, ORDERED_HTTP, extra).unwrap();
            let deps: toml::Table = toml::from_str(&content).unwrap();
            for (name, features) in [
                ("utoipa", vec!["indexmap"]),
                ("indexmap", vec!["serde", "std"]),
                ("serde_json", vec!["preserve_order"]),
            ] {
                let dep = deps[name].as_table().unwrap();
                assert_eq!(dep["workspace"].as_bool(), Some(true));
                assert!(!dep.contains_key("version"));
                if mode == WorkspaceDepsMode::WorkspaceVersion {
                    assert_eq!(dep["features"], toml::Value::from(features));
                } else {
                    assert!(!dep.contains_key("features"));
                }
            }
        }
    }
}
