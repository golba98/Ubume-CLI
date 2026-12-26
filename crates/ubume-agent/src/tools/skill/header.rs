//! A skill file: its header between two `---` lines and the text below. Reference:
//! `dsh-skill-filesystem` (`parseSkillFile`), which reads the header with the npm package
//! `yaml` as YAML 1.2 with the core schema.
//!
//! Only the parser of `yaml-rust2` is used. What a scalar means, which keys repeat and how far
//! aliases may go are decided here, as `yaml` decides them.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;

use regex::Regex;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, TScalarStyle};

/// The most an anchor may be repeated, counted with what is inside it.
const MAX_ALIASES: u64 = 100;
/// Deeper headers are refused rather than walked.
const MAX_DEPTH: usize = 100;
const TAGS: &str = "tag:yaml.org,2002:";

/// What a skill file says.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub name: String,
    pub description: String,
    pub when_to_use: Option<String>,
    pub model_invocable: bool,
    pub user_invocable: bool,
    /// The text below the header, trimmed.
    pub content: String,
}

/// Whether `name` may name a skill.
pub fn is_skill_name(name: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| fixed("^[a-z0-9]+(?:-[a-z0-9]+)*$"));
    NAME.is_match(name)
}

fn fixed(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is written in this program")
}

/// Reads a skill file; None when the harness leaves such a file out.
pub fn parse(raw: &str) -> Option<Header> {
    let (yaml, body) = split(raw)?;
    let fields = mapping(yaml)?;
    // A key that comes twice through an alias counts the last time.
    let get = |key: &str| {
        let entry = fields.iter().rev().find(|(name, _)| name == key);
        entry.map(|(_, value)| value)
    };
    let text = |key: &str| match get(key) {
        Some(Value::Text(text)) if !text.is_empty() => Some(text.clone()),
        _ => None,
    };
    let name = text("name")?;
    let description = text("description")?;
    let legacy = ["disableModelInvocation", "modelInvocable", "userInvocable"];
    if !is_skill_name(&name) || legacy.into_iter().any(|key| get(key).is_some()) {
        return None;
    }
    // None: the key is not there. A value that is no boolean refuses the file.
    let flag = |key: &str| get(key).map(boolean);
    let disabled = flag("disable-model-invocation");
    let user = flag("user-invocable");
    if disabled == Some(None) || user == Some(None) {
        return None;
    }
    Some(Header {
        name,
        description,
        when_to_use: text("whenToUse"),
        model_invocable: disabled != Some(Some(true)),
        user_invocable: user != Some(Some(false)),
        content: ubume_text::js::trim(body).to_string(),
    })
}

/// The header and the body.
fn split(raw: &str) -> Option<(&str, &str)> {
    let is_fence = |line: &str| line.strip_suffix('\r').unwrap_or(line) == "---";
    let (first, rest) = raw.split_once('\n')?;
    if !is_fence(first) {
        return None;
    }
    let mut at = 0;
    loop {
        let (line, after) = match rest[at..].split_once('\n') {
            Some((line, after)) => (line, Some(after)),
            None => (&rest[at..], None),
        };
        if is_fence(line) {
            return Some((&rest[..at], after.unwrap_or_default()));
        }
        after?;
        at += line.len() + 1;
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    /// A mapping, a list or another object.
    Object,
}

fn boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::Number(number) if *number == 1.0 => Some(true),
        Value::Number(number) if *number == 0.0 => Some(false),
        Value::Text(text) => match text.to_lowercase().as_str() {
            "1" if text == "1" => Some(true),
            "0" if text == "0" => Some(false),
            "true" | "yes" | "on" => Some(true),
            "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Default)]
struct Events(Vec<Event>);

impl MarkedEventReceiver for Events {
    fn on_event(&mut self, event: Event, _: Marker) {
        self.0.push(event);
    }
}

/// The entries of the header's mapping under their text keys; None when the header is not a
/// mapping or `yaml` refuses it.
fn mapping(yaml: &str) -> Option<Vec<(String, Value)>> {
    // `yaml` refuses a tab that indents; the parser here lets some through.
    if doubtful(yaml) {
        return None;
    }
    let mut lines = yaml.split('\n');
    if lines.any(|line| line.starts_with('\t') && !ubume_text::js::trim(line).is_empty()) {
        return None;
    }
    let mut events = Events::default();
    // A tab after a top-level key separates it from its value, which the parser refuses.
    static TAB: LazyLock<Regex> = LazyLock::new(|| fixed(r"(?m)^([A-Za-z][\w-]*:) *\t[ \t]*"));
    Parser::new_from_str(&TAB.replace_all(yaml, "${1} "))
        .load(&mut events, true)
        .ok()?;
    let documents = events.0.iter().filter(|e| **e == Event::DocumentStart);
    if documents.count() != 1 {
        return None;
    }
    let mut events = events.0.into_iter();
    events.find(|event| *event == Event::DocumentStart)?;
    let mut walk = Walk {
        events,
        anchors: HashMap::new(),
        top: Vec::new(),
    };
    let start = walk.events.next()?;
    let is_map = matches!(&start, Event::MappingStart(_, tag) if !is_tag(tag, "set"));
    walk.node(start, 0)?;
    is_map.then_some(walk.top)
}

/// Whether `yaml` might make something else of the header than the parser here does, in a way
/// that can change what a skill allows. Such a header is refused: it asks for a CR that does not
/// end a line, which `yaml` keeps as text, or has a line of nothing but a colon.
fn doubtful(yaml: &str) -> bool {
    let lone_cr = yaml.replace("\r\n", "\n").contains('\r');
    lone_cr || yaml.lines().any(|line| ubume_text::js::trim(line) == ":")
}

fn is_tag(tag: &Option<Tag>, name: &str) -> bool {
    tag.as_ref()
        .is_some_and(|tag| format!("{}{}", tag.handle, tag.suffix) == format!("{TAGS}{name}"))
}

/// How much an alias of a node repeats.
enum Shape {
    Scalar,
    Collection(Vec<Rc<Shape>>),
    Alias(usize),
}

struct Anchor {
    value: Value,
    shape: Rc<Shape>,
    count: u64,
    /// The weight of one repetition; 0 until it is first needed.
    weight: u64,
}

struct Walk {
    events: std::vec::IntoIter<Event>,
    anchors: HashMap<usize, Anchor>,
    top: Vec<(String, Value)>,
}

/// A node that has been read.
struct Node {
    value: Value,
    shape: Rc<Shape>,
    /// Whether it may not be the same key as another: not so for aliases and collections.
    plain_key: bool,
}

impl Walk {
    fn weight(&self, shape: &Shape) -> u64 {
        match shape {
            Shape::Scalar => 1,
            Shape::Collection(items) => {
                let weights = items.iter().map(|item| self.weight(item));
                weights.max().unwrap_or(0)
            }
            Shape::Alias(id) => self
                .anchors
                .get(id)
                .map_or(0, |anchor| anchor.count.saturating_mul(anchor.weight)),
        }
    }

    fn keep(&mut self, id: usize, value: &Value, shape: &Rc<Shape>) {
        if id == 0 {
            return;
        }
        let anchor = self.anchors.entry(id).or_insert(Anchor {
            value: value.clone(),
            shape: Rc::clone(shape),
            count: 1,
            weight: 0,
        });
        anchor.value = value.clone();
        anchor.shape = Rc::clone(shape);
    }

    fn alias(&mut self, id: usize) -> Option<Node> {
        let shape = Rc::clone(&self.anchors.get(&id)?.shape);
        let weight = match self.anchors[&id].weight {
            0 => self.weight(&shape),
            known => known,
        };
        let anchor = self.anchors.get_mut(&id)?;
        anchor.count += 1;
        anchor.weight = weight;
        let used = anchor.count.saturating_mul(weight);
        (used <= MAX_ALIASES).then(|| Node {
            value: anchor.value.clone(),
            shape: Rc::new(Shape::Alias(id)),
            plain_key: false,
        })
    }

    /// Reads the node that `start` begins.
    fn node(&mut self, start: Event, depth: usize) -> Option<Node> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (value, shape) = match start {
            Event::Alias(id) => return self.alias(id),
            Event::Scalar(mut text, style, id, tag) => {
                // The parser gives a block without text one line break; `yaml` gives nothing.
                if matches!(style, TScalarStyle::Literal | TScalarStyle::Folded) && text == "\n" {
                    text.clear();
                }
                let value = scalar(text, style, tag)?;
                let shape = Rc::new(Shape::Scalar);
                self.keep(id, &value, &shape);
                (value, shape)
            }
            Event::SequenceStart(id, tag) => {
                // Known while its items are read, for an alias among them.
                self.keep(id, &Value::Object, &Rc::new(Shape::Collection(Vec::new())));
                let pairs = is_tag(&tag, "omap") || is_tag(&tag, "pairs");
                let mut items = Vec::new();
                let mut keys = Vec::new();
                loop {
                    let next = self.events.next()?;
                    if next == Event::SequenceEnd {
                        break;
                    }
                    // Lists of pairs hold mappings of one entry only.
                    if pairs {
                        let Event::MappingStart(..) = next else {
                            return None;
                        };
                        let entries = self.entries(depth + 1, false)?;
                        if entries.len() > 1 {
                            return None;
                        }
                        for entry in entries {
                            if is_tag(&tag, "omap") && keys.contains(&entry.key) {
                                return None;
                            }
                            keys.push(entry.key);
                            items.push(entry.shape);
                        }
                    } else {
                        items.push(self.node(next, depth + 1)?.shape);
                    }
                }
                let shape = Rc::new(Shape::Collection(items));
                self.keep(id, &Value::Object, &shape);
                (Value::Object, shape)
            }
            Event::MappingStart(id, tag) => {
                self.keep(id, &Value::Object, &Rc::new(Shape::Collection(Vec::new())));
                let entries = self.entries(depth + 1, depth == 0)?;
                if is_tag(&tag, "set") && entries.iter().any(|entry| !entry.null) {
                    return None;
                }
                let items = entries.into_iter().map(|entry| entry.shape).collect();
                let shape = Rc::new(Shape::Collection(items));
                self.keep(id, &Value::Object, &shape);
                (Value::Object, shape)
            }
            _ => return None,
        };
        let plain_key = value != Value::Object;
        Some(Node {
            value,
            shape,
            plain_key,
        })
    }

    /// The entries of a mapping, after its start. A key that repeats refuses the header.
    fn entries(&mut self, depth: usize, top: bool) -> Option<Vec<Entry>> {
        let mut entries = Vec::new();
        let mut seen: Vec<Value> = Vec::new();
        loop {
            let next = self.events.next()?;
            if next == Event::MappingEnd {
                return Some(entries);
            }
            let key = self.node(next, depth)?;
            if key.plain_key {
                if seen.contains(&key.value) {
                    return None;
                }
                seen.push(key.value.clone());
            }
            let next = self.events.next()?;
            let value = self.node(next, depth)?;
            if top && let Value::Text(name) = &key.value {
                self.top.push((name.clone(), value.value.clone()));
            }
            entries.push(Entry {
                key: key.value,
                null: value.value == Value::Null,
                shape: Rc::new(Shape::Collection(vec![key.shape, value.shape])),
            });
        }
    }
}

struct Entry {
    key: Value,
    /// Whether its value is null.
    null: bool,
    shape: Rc<Shape>,
}

/// What a scalar means; None when `yaml` refuses it, or when it asks for a merge, which is not
/// done here and could change what a skill allows.
fn scalar(text: String, style: TScalarStyle, tag: Option<Tag>) -> Option<Value> {
    let plain = style == TScalarStyle::Plain;
    let Some(tag) = tag else {
        return Some(if plain {
            core(&text).unwrap_or(Value::Text(text))
        } else {
            Value::Text(text)
        });
    };
    let name = format!("{}{}", tag.handle, tag.suffix);
    Some(match name.strip_prefix(TAGS) {
        Some("merge") => return None,
        Some("binary") => Value::Object,
        Some("timestamp") => {
            static DATE: LazyLock<Regex> = LazyLock::new(|| {
                fixed(
                    r"^[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}(?:(?:t|T|[ \t]+)[0-9]{1,2}:[0-9]{1,2}:[0-9]{1,2}(\.[0-9]+)?(?:[ \t]*(Z|[-+][012]?[0-9](?::[0-9]{2})?))?)?$",
                )
            });
            return DATE.is_match(&text).then_some(Value::Object);
        }
        // A tag of a type takes effect only on text that could be of that type.
        Some(kind @ ("null" | "bool" | "int" | "float")) => match core(&text) {
            Some(value @ Value::Null) if kind == "null" => value,
            Some(value @ Value::Bool(_)) if kind == "bool" => value,
            Some(value @ Value::Number(_)) if kind == "int" && is_integer(&text) => value,
            Some(value @ Value::Number(_)) if kind == "float" && !is_integer(&text) => value,
            _ => Value::Text(text),
        },
        _ => Value::Text(text),
    })
}

fn is_integer(text: &str) -> bool {
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    text.starts_with("0o")
        || text.starts_with("0x")
        || digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// A plain scalar of the core schema that is not text.
fn core(text: &str) -> Option<Value> {
    static DECIMAL: LazyLock<Regex> =
        LazyLock::new(|| fixed(r"^[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][-+]?[0-9]+)?$"));
    let radix = |prefix: &str, radix: u32| {
        let digits = text.strip_prefix(prefix)?;
        (!digits.is_empty() && digits.chars().all(|c| c.is_digit(radix))).then(|| {
            let value = digits.chars().filter_map(|c| c.to_digit(radix));
            Value::Number(value.fold(0.0, |sum, d| sum * f64::from(radix) + f64::from(d)))
        })
    };
    Some(match text {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        ".nan" | ".NaN" | ".NAN" => Value::Number(f64::NAN),
        _ => match text.trim_start_matches(['-', '+']) {
            ".inf" | ".Inf" | ".INF" if text.len() <= 5 => {
                Value::Number(if text.starts_with('-') {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                })
            }
            _ if DECIMAL.is_match(text) => Value::Number(text.parse().ok()?),
            _ => return radix("0o", 8).or_else(|| radix("0x", 16)),
        },
    })
}
