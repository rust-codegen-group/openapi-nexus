//! Generate the repository's TypeScript consumer fixtures in one Rust process.

use std::collections::HashSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::LazyLock;

use openapi_nexus::OpenApiCodeGenerator;
use openapi_nexus::codegen::GeneratorType;
use openapi_nexus::config::{Config, ConfigLoader, GlobalConfig};
use regex::Regex;
use toml::{Table, Value};

const GENERATOR: GeneratorType = GeneratorType::TypeScriptFetch;
const MANIFEST: &str = "tests/generated-clients/typescript/fixtures.txt";
const FIXTURES: &str = "tests/fixtures/valid";
const CONFIG: &str = "tests/generated-clients/config.toml";

static OUTPUT_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$").unwrap());
static FIXTURE_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_-]+(/[a-zA-Z0-9_-]+)*\.(yaml|yml|json)$").unwrap());

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Pack,
    Source,
}

impl Kind {
    fn roots_file(self) -> &'static str {
        match self {
            Self::Pack => "pack-roots.txt",
            Self::Source => "source-roots.txt",
        }
    }
}

#[derive(Debug)]
struct Fixture {
    kind: Kind,
    name: String,
    input: PathBuf,
    overrides: Table,
}

fn parse_plan(manifest: &Path, fixtures: &Path, source: &str) -> Result<Vec<Fixture>, String> {
    let mut plan = Vec::new();
    let mut names = HashSet::new();
    for (index, line) in source.lines().enumerate() {
        let error = |detail| format!("{}:{}: {detail}", manifest.display(), index + 1);
        let mut fields = line.split_ascii_whitespace();
        let kind = match fields.next() {
            None => continue,
            Some(word) if word.starts_with('#') => continue,
            Some("pack") => Kind::Pack,
            Some("source") => Kind::Source,
            Some(word) => return Err(error(format!("invalid fixture kind: {word}"))),
        };
        let name = fields.next().unwrap_or_default();
        if !OUTPUT_NAME.is_match(name) {
            return Err(error(format!("invalid output basename: {name}")));
        }
        let fixture = fields.next().unwrap_or_default();
        let input = fixtures.join(fixture);
        if !FIXTURE_PATH.is_match(fixture) || !input.is_file() {
            return Err(error(format!("invalid or missing fixture: {fixture}")));
        }
        if !names.insert(name) {
            return Err(error(format!("duplicate output basename: {name}")));
        }

        // Reject invalid overrides before writing any SDK: the generator may
        // otherwise fall back to defaults, silently changing fixture coverage.
        let mut overrides = Table::new();
        for option in fields {
            let Some((key, value)) = fixture_option(option) else {
                return Err(error(format!(
                    "invalid generator option for {name}: {option}"
                )));
            };
            if overrides.insert(key.to_owned(), value).is_some() {
                return Err(error(format!(
                    "duplicate generator option for {name}: {key}"
                )));
            }
        }
        if kind == Kind::Pack {
            overrides.insert("toolchain".to_owned(), Value::String("vp".to_owned()));
        }
        plan.push(Fixture {
            kind,
            name: name.to_owned(),
            input,
            overrides,
        });
    }
    if ![Kind::Pack, Kind::Source]
        .into_iter()
        .all(|kind| plan.iter().any(|fixture| fixture.kind == kind))
    {
        return Err(format!(
            "{}: expected both pack and source fixtures",
            manifest.display()
        ));
    }
    Ok(plan)
}

fn fixture_option(option: &str) -> Option<(&str, Value)> {
    let (key, value) = option.split_once('=')?;
    let typed = match (key, value) {
        ("emit_type_guards" | "emit_enum_constants", "true" | "false") => {
            Value::Boolean(value == "true")
        }
        ("property_naming", "preserve" | "camelCase")
        | ("tagged_union_strategy" | "untagged_union_strategy", "firstMatch" | "strict" | "raw") => {
            Value::String(value.to_owned())
        }
        _ => return None,
    };
    Some((key, typed))
}

fn path_text(path: &Path) -> Result<String, Box<dyn Error>> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("fixture path must be UTF-8: {}", path.display()).into())
}

fn generate(root: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    if !fs::symlink_metadata(output).is_ok_and(|metadata| metadata.is_dir())
        || fs::read_dir(output)?.next().transpose()?.is_some()
    {
        return Err(format!("expected an empty output directory: {}", output.display()).into());
    }
    let output = output.canonicalize()?;
    let manifest = root.join(MANIFEST);
    let source = fs::read_to_string(&manifest)
        .map_err(|error| format!("could not read {}: {error}", manifest.display()))?;
    let plan = parse_plan(&manifest, &root.join(FIXTURES), &source)?;
    let settings = ConfigLoader::load_from_file(root.join(CONFIG))?;
    for fixture in &plan {
        let destination = output.join(&fixture.name);
        let mut generators = settings.generators.clone();
        generators
            .entry(GENERATOR)
            .or_default()
            .extend(fixture.overrides.clone());
        let config = Config {
            input: path_text(&fixture.input)?,
            global: GlobalConfig {
                output: Some(path_text(&destination)?),
                generators: Some(vec![GENERATOR]),
            },
            transport: settings.transport.clone(),
            generators,
        };
        let report = OpenApiCodeGenerator::new(&config)
            .generate(&config)
            .map_err(|error| format!("{}: {error}", fixture.name))?;
        if !report.is_success() {
            for failure in report.failures {
                eprintln!("{}: {failure}", fixture.name);
            }
            return Err(format!("failed to generate TypeScript fixture: {}", fixture.name).into());
        }
        if !destination.is_dir() {
            return Err(format!(
                "missing generated TypeScript project: {}",
                destination.display()
            )
            .into());
        }
    }
    for kind in [Kind::Pack, Kind::Source] {
        let roots = plan
            .iter()
            .filter(|fixture| fixture.kind == kind)
            .map(|fixture| fixture.name.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(output.join(kind.roots_file()), format!("{roots}\n"))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(output), None) => {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"));
            match generate(root, Path::new(&output)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("Usage: generate_typescript_fixtures <empty-output-directory>");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INPUT: &str = "typescript-additional-properties.yaml";

    fn parse(source: &str) -> Result<Vec<Fixture>, String> {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURES);
        parse_plan(Path::new("fixtures.txt"), &fixtures, source)
    }

    #[test]
    fn plan_preserves_order_and_typed_overrides() {
        let source = format!(
            "# fixture plan\npack beta {INPUT} emit_type_guards=true\nsource alpha {INPUT} property_naming=camelCase\npack gamma {INPUT}"
        );
        let plan = parse(&source).unwrap();
        assert_eq!(
            plan.iter()
                .map(|fixture| fixture.name.as_str())
                .collect::<Vec<_>>(),
            ["beta", "alpha", "gamma"]
        );
        assert_eq!(plan[0].overrides["toolchain"].as_str(), Some("vp"));
        assert_eq!(plan[0].overrides["emit_type_guards"].as_bool(), Some(true));
        assert!(!plan[1].overrides.contains_key("toolchain"));
        assert_eq!(
            plan[1].overrides["property_naming"].as_str(),
            Some("camelCase")
        );
    }

    #[test]
    fn rejects_bad_last_rows_before_generation() {
        let valid = format!("pack packed {INPUT}\nsource isolated {INPUT}\n");
        let cases = [
            (
                format!("pack packed {INPUT}"),
                "duplicate output basename: packed",
            ),
            (
                format!("pack new {INPUT} emit_type_guards=yes"),
                "invalid generator option for new: emit_type_guards=yes",
            ),
            (
                format!("pack new {INPUT} tagged_union_strategy=raw tagged_union_strategy=strict"),
                "duplicate generator option for new: tagged_union_strategy",
            ),
            (
                "pack new ../outside.yaml".to_owned(),
                "invalid or missing fixture: ../outside.yaml",
            ),
            (
                format!("pack ../new {INPUT}"),
                "invalid output basename: ../new",
            ),
        ];
        for (row, detail) in cases {
            assert_eq!(
                parse(&format!("{valid}{row}")).unwrap_err(),
                format!("fixtures.txt:3: {detail}")
            );
        }
        assert_eq!(
            parse(&format!("pack packed {INPUT}")).unwrap_err(),
            "fixtures.txt: expected both pack and source fixtures"
        );
    }
}
