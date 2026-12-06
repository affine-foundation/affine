// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Namespace {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Namespaces {
    package: BTreeMap<String, Namespace>,
    subsystem: BTreeMap<String, Namespace>,
    class: BTreeMap<String, Namespace>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassFile {
    class: Class,
    #[serde(default)]
    message: Vec<Message>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Class {
    package: String,
    subsystem: String,
    class: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Active,
    Retired,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    number: u16,
    severity: char,
    pub status: Status,
    pub text: String,
    pub description: String,
    pub solution: Option<String>,
    pub hint: Option<String>,
    #[serde(default)]
    args: Vec<Argument>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Argument {
    name: String,
    ty: ArgumentType,
    fmt: ArgumentFormat,
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ArgumentType {
    U8,
    U16,
    U32,
    U64,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ArgumentFormat {
    Hex,
    Dec,
}

// DIAG 8 allows 240 command bytes, including the nine-byte MSGNOH
// prefix and the 37-byte log record header.
const MAX_TEXT_LEN: usize = 240 - 9 - 37;

impl ArgumentType {
    fn rust_type(&self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
        }
    }

    fn hex_width(&self) -> u8 {
        match self {
            Self::U8 => 2,
            Self::U16 => 4,
            Self::U32 => 8,
            Self::U64 => 16,
        }
    }

    fn decimal_width(&self) -> u8 {
        match self {
            Self::U8 => 3,
            Self::U16 => 5,
            Self::U32 => 10,
            Self::U64 => 20,
        }
    }
}

pub struct Catalog {
    namespaces: Namespaces,
    pub messages: BTreeMap<String, Message>,
    pub digest: u64,
}

impl Catalog {
    pub fn load(root: &Path) -> Result<Self> {
        let namespace_path = root.join("namespaces.toml");
        let namespace_text = fs::read_to_string(&namespace_path)
            .with_context(|| format!("reading {}", namespace_path.display()))?;
        let namespaces: Namespaces = toml::from_str(&namespace_text)
            .with_context(|| format!("parsing {}", namespace_path.display()))?;
        for (width, entries) in [
            (3, &namespaces.package),
            (2, &namespaces.subsystem),
            (2, &namespaces.class),
        ] {
            for (code, namespace) in entries {
                ensure!(
                    code.len() == width && code.bytes().all(|byte| byte.is_ascii_uppercase()),
                    "invalid namespace code {code}"
                );
                ensure!(!namespace.name.trim().is_empty(), "empty name for {code}");
            }
        }

        let mut messages = BTreeMap::new();
        let mut digest = 0xcbf29ce484222325;
        hash_file(&mut digest, "namespaces.toml", &namespace_text);

        for package in children(root, true)? {
            for subsystem in children(&package, true)? {
                for file in children(&subsystem, false)? {
                    let relative = file.strip_prefix(root)?;
                    let text = fs::read_to_string(&file)
                        .with_context(|| format!("reading {}", file.display()))?;
                    let class: ClassFile = toml::from_str(&text)
                        .with_context(|| format!("parsing {}", file.display()))?;
                    let Class {
                        package,
                        subsystem,
                        class: class_code,
                    } = class.class;
                    let expected = format!("{package}/{subsystem}/{class_code}.toml");
                    ensure!(
                        relative == Path::new(&expected),
                        "{} must match class path {expected}",
                        relative.display()
                    );
                    ensure!(
                        namespaces.package.contains_key(&package),
                        "unknown package {package}"
                    );
                    ensure!(
                        namespaces.subsystem.contains_key(&subsystem),
                        "unknown subsystem {subsystem}"
                    );
                    ensure!(
                        namespaces.class.contains_key(&class_code),
                        "unknown class {class_code}"
                    );
                    hash_file(&mut digest, &expected, &text);

                    let mut numbers = BTreeSet::new();
                    for message in class.message {
                        let id = format!(
                            "{package}{subsystem}{class_code}{:03}{}",
                            message.number, message.severity
                        );
                        ensure!(
                            numbers.insert(message.number),
                            "{expected} reuses number {}",
                            message.number
                        );
                        message
                            .validate(&id)
                            .with_context(|| format!("{expected} {id}"))?;
                        messages.insert(id, message);
                    }
                }
            }
        }

        ensure!(!messages.is_empty(), "empty message catalog");
        Ok(Self {
            namespaces,
            messages,
            digest,
        })
    }

    pub fn class_names(&self, subsystem: &str, class: &str) -> (Option<&str>, Option<&str>) {
        (
            self.namespaces
                .subsystem
                .get(subsystem)
                .map(|entry| entry.name.as_str()),
            self.namespaces
                .class
                .get(class)
                .map(|entry| entry.name.as_str()),
        )
    }

    pub fn rust_source(&self) -> Result<String> {
        let mut source = String::new();
        writeln!(
            source,
            "/// 64-bit FNV-1a fingerprint of the catalog files.\npub const DIGEST: u64 = 0x{:016X};\n",
            self.digest
        )?;
        // Only message IDs live in `ids`, so `use ids::*` cannot shadow
        // anything but catalog names.
        writeln!(source, "pub mod ids {{\nuse super::{{MAX_ARGS, Message, Part, Record}};\n")?;
        let mut max_text_len = 0;
        for (id, message) in &self.messages {
            if message.status == Status::Retired {
                continue;
            }
            let (parts, text_len) = message.rust_template()?;
            max_text_len = max_text_len.max(text_len);

            for line in message.documentation(id).lines() {
                writeln!(source, "#[doc = {line:?}]")?;
            }
            let table = format!("Message {{ id: {id:?}, parts: &[{parts}] }}");
            if message.args.is_empty() {
                writeln!(
                    source,
                    "pub const {id}: Record = Record::new(&{table}, [0; MAX_ARGS]);\n"
                )?;
                continue;
            }
            writeln!(source, "#[allow(non_snake_case)]\n#[must_use]")?;
            write!(source, "pub fn {id}(")?;
            for (index, argument) in message.args.iter().enumerate() {
                if index != 0 {
                    write!(source, ", ")?;
                }
                write!(source, "r#{}: {}", argument.name, argument.ty.rust_type())?;
            }
            writeln!(source, ") -> Record {{")?;
            writeln!(source, "    static MESSAGE: Message = {table};")?;
            write!(source, "    Record::new(&MESSAGE, [")?;
            for index in 0..4 {
                match message.args.get(index) {
                    Some(argument) => write!(source, "r#{} as u64, ", argument.name)?,
                    None => write!(source, "0, ")?,
                }
            }
            writeln!(source, "])\n}}\n")?;
        }
        writeln!(source, "}}\npub use ids::*;\n")?;
        writeln!(
            source,
            "/// Longest rendered console text of any active message, in bytes.\npub const MAX_TEXT_LEN: usize = {max_text_len};"
        )?;
        Ok(source)
    }
}

pub fn severity_name(severity: char) -> Option<&'static str> {
    match severity {
        'V' => Some("Verbose"),
        'I' => Some("Information"),
        'W' => Some("Warning"),
        'E' => Some("Error"),
        'C' => Some("Critical"),
        'X' => Some("Fatal"),
        _ => None,
    }
}

impl Message {
    pub fn documentation(&self, id: &str) -> String {
        let severity = severity_name(self.severity).expect("validated message severity");
        let mut docs = format!(
            "{}\n\n**Severity** — {severity}\n\n**Console** — `{id} {}`\n",
            self.description, self.text
        );

        if !self.args.is_empty() {
            docs.push_str("\n**Arguments**\n\n");
            for argument in &self.args {
                let format = match argument.fmt {
                    ArgumentFormat::Dec => "decimal without zero padding".to_owned(),
                    ArgumentFormat::Hex => format!(
                        "{} uppercase hexadecimal digits, zero-padded",
                        argument.ty.hex_width()
                    ),
                };
                docs.push_str(&format!(
                    "- `{}` (`{}`) — {format}.\n",
                    argument.name,
                    argument.ty.rust_type()
                ));
                if let Some(description) = &argument.description {
                    docs.push_str(&format!("  {description}\n"));
                }
            }
        }

        if let Some(solution) = &self.solution {
            docs.push_str(&format!("\n**Operator action**\n\n{solution}\n"));
        }
        if let Some(hint) = &self.hint {
            docs.push_str(&format!("\n**Hint**\n\n{hint}\n"));
        }
        docs
    }

    fn validate(&self, id: &str) -> Result<()> {
        ensure!(self.number <= 999, "message number exceeds 999");
        ensure!(
            severity_name(self.severity).is_some() && (self.severity != 'X' || id == "AFNSYFE001X"),
            "invalid severity"
        );
        ensure!(!self.description.trim().is_empty(), "empty description");
        if matches!(self.severity, 'E' | 'C' | 'X') {
            ensure!(
                self.solution
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty()),
                "missing solution"
            );
        }
        ensure!(
            !self.text.is_empty() && self.text.len() <= 60,
            "template must have 1 to 60 bytes"
        );
        ensure!(self.args.len() <= 4, "at most four arguments are supported");
        let mut names = BTreeSet::new();
        for argument in &self.args {
            let mut bytes = argument.name.bytes();
            ensure!(
                !matches!(argument.name.as_str(), "self" | "super" | "crate")
                    && bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
                    && bytes.all(|byte| byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || byte == b'_'),
                "invalid argument name {}",
                argument.name
            );
            ensure!(
                names.insert(&argument.name),
                "duplicate argument {}",
                argument.name
            );
        }
        let (_, text_len) = self.rust_template()?;
        ensure!(
            text_len <= MAX_TEXT_LEN,
            "rendered message may exceed {MAX_TEXT_LEN} bytes"
        );
        Ok(())
    }

    /// Returns the `Part` table source and the maximum rendered length.
    fn rust_template(&self) -> Result<(String, usize)> {
        let mut result = String::new();
        let mut text_len = 0;
        let mut used = BTreeSet::new();
        let mut rest = self.text.as_str();
        while let Some((literal, placeholder)) = rest.split_once('{') {
            validate_literal(literal)?;
            if !literal.is_empty() {
                write!(result, "Part::Text({literal:?}), ")?;
            }
            text_len += literal.len();
            let (name, tail) = placeholder
                .split_once('}')
                .context("unclosed placeholder")?;
            let index = self
                .args
                .iter()
                .position(|arg| arg.name == name)
                .with_context(|| format!("unknown placeholder {{{name}}}"))?;
            let arg = &self.args[index];
            used.insert(index);
            let width = match arg.fmt {
                ArgumentFormat::Dec => {
                    write!(result, "Part::Dec {{ arg: {index} }}, ")?;
                    arg.ty.decimal_width()
                }
                ArgumentFormat::Hex => {
                    let width = arg.ty.hex_width();
                    write!(result, "Part::Hex {{ arg: {index}, width: {width} }}, ")?;
                    width
                }
            };
            text_len += usize::from(width);
            rest = tail;
        }
        validate_literal(rest)?;
        if !rest.is_empty() {
            write!(result, "Part::Text({rest:?}), ")?;
        }
        ensure!(used.len() == self.args.len(), "unused template argument");
        Ok((result, text_len + rest.len()))
    }
}

fn validate_literal(text: &str) -> Result<()> {
    ensure!(
        text.bytes().all(|byte| byte.is_ascii_uppercase()
            || byte.is_ascii_digit()
            || b" .,-()/=:".contains(&byte)),
        "unsupported character in template text {text:?}"
    );
    Ok(())
}

fn children(dir: &Path, directories: bool) -> Result<Vec<PathBuf>> {
    let mut children = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if (directories && kind.is_dir())
            || (!directories && kind.is_file() && path.extension().is_some_and(|ext| ext == "toml"))
        {
            children.push(path);
        }
    }
    children.sort_unstable();
    Ok(children)
}

fn hash_file(digest: &mut u64, path: &str, text: &str) {
    // FNV-1a fingerprints the sorted catalog files for operator lookup.
    for byte in path.bytes().chain([0]).chain(text.bytes()).chain([0]) {
        *digest = (*digest ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
}
