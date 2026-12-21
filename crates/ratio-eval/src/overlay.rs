//! Load a bounded value overlay against an already checked and lowered package.

use std::collections::BTreeMap;

use ratio_check::tune::Range;
use ratio_ir::{ItemKind, Package, Program};

use crate::value::{Json, Repr, Value};

/// Maximum overlay JSON size in bytes.
pub const MAX_OVERLAY_BYTES: usize = 8 * 1024;

/// Exact identity of the code and an optional overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pin {
    pub closure_hash: [u8; 32],
    pub overlay_hash: Option<[u8; 32]>,
}

/// Scalar data carried through the overlay channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TuneValue {
    Int(i64),
    Text(String),
}

impl TuneValue {
    pub(crate) fn to_runtime_value(&self, heap: &crate::Heap) -> Result<Value, crate::Fault> {
        match self {
            Self::Int(value) => Ok(Value::int(*value)),
            Self::Text(value) => Value::new_text(heap, value.clone()),
        }
    }
}

/// An overlay selected by the host under its exact approved pin.
#[derive(Clone, Debug)]
pub struct ApprovedOverlay(Overlay);

impl ApprovedOverlay {
    /// Match a loaded overlay against the host's previously approved identity.
    pub fn new(overlay: Overlay, approved: Pin) -> Result<Self, OverlayError> {
        if overlay.pin() != approved {
            return Err(OverlayError::ApprovalRequired);
        }
        Ok(Self(overlay))
    }

    pub(crate) fn overlay(&self) -> &Overlay {
        &self.0
    }
}

/// An overlay whose values fit the declarations in its pinned closure.
#[derive(Clone, Debug)]
pub struct Overlay {
    package: String,
    pin: Pin,
    values: BTreeMap<String, TuneValue>,
}

/// Why a document could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayError {
    TooLarge,
    InvalidDocument,
    PackageMismatch,
    ClosureMismatch,
    ApprovalRequired,
    UnknownTune(String),
    OutsideRange(String),
}

/// Outcome of reviewing a previously loaded overlay against another closure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rebase {
    Unchanged,
    /// Still pinned to the old closure. A new evaluation is required.
    NeedsReevaluation,
    /// The proposed new closure no longer accepts the overlay.
    Dropped(OverlayError),
}

impl Overlay {
    /// Validate strict JSON against the named closure's compiled tune declarations.
    pub fn load(program: &Program, document: &str) -> Result<Self, OverlayError> {
        if document.len() > MAX_OVERLAY_BYTES {
            return Err(OverlayError::TooLarge);
        }
        let doc = crate::json::parse_unique(&crate::Heap::unmetered(), document)
            .map_err(|_| OverlayError::InvalidDocument)?;
        let fields = members(&doc)?;
        if fields.len() != 3 {
            return Err(OverlayError::InvalidDocument);
        }
        let field = |name: &str| {
            fields.iter().find(|(key, _)| key.as_text() == Some(name))
                .map(|(_, value)| value)
                .ok_or(OverlayError::InvalidDocument)
        };
        let name = json_text(field("package")?)?;
        let base_hash = json_text(field("base_closure_hash")?)?;
        let package = find_package(program, name)?;
        if package.closure_hash_hex() != base_hash {
            return Err(OverlayError::ClosureMismatch);
        }
        let mut values = BTreeMap::new();
        for (key, value) in members(field("values")?)? {
            let key = key.as_text().ok_or(OverlayError::InvalidDocument)?;
            let value = match json(value)? {
                Json::Int(value) => TuneValue::Int(*value),
                Json::Str(value) => TuneValue::Text(value.as_str().to_owned()),
                _ => return Err(OverlayError::OutsideRange(key.to_owned())),
            };
            if values.insert(key.to_owned(), value).is_some() {
                return Err(OverlayError::InvalidDocument);
            }
        }
        validate(program, package, &values)?;
        Ok(Self {
            package: name.to_owned(),
            pin: Pin {
                closure_hash: package.closure_hash,
                overlay_hash: Some(hash(name, base_hash, &values)),
            },
            values,
        })
    }

    /// Compare against another closure without changing the pinned overlay.
    pub fn rebase(&self, program: &Program) -> Rebase {
        let validated = find_package(program, &self.package).and_then(|package| {
            validate(program, package, &self.values)?;
            Ok(package)
        });
        match validated {
            Ok(package) if package.closure_hash == self.pin.closure_hash => Rebase::Unchanged,
            Ok(_) => Rebase::NeedsReevaluation,
            Err(reason) => Rebase::Dropped(reason),
        }
    }

    /// The package whose entry can use this overlay.
    pub fn package(&self) -> &str {
        &self.package
    }

    /// The exact pair to use for approval.
    pub fn pin(&self) -> Pin {
        self.pin
    }

    /// Validated data, keyed by package-local tune name.
    pub fn values(&self) -> &BTreeMap<String, TuneValue> {
        &self.values
    }
}

fn find_package<'a>(program: &'a Program, name: &str) -> Result<&'a Package, OverlayError> {
    program.packages.iter().find(|package| package.name == name)
        .ok_or(OverlayError::PackageMismatch)
}

fn validate(
    program: &Program,
    package: &Package,
    values: &BTreeMap<String, TuneValue>,
) -> Result<(), OverlayError> {
    let declarations: BTreeMap<_, _> = package.modules.iter()
        .filter_map(|module| program.modules.get(*module as usize))
        .flat_map(|module| module.items.iter().flatten())
        .filter_map(|item| match &item.kind {
            ItemKind::Const { tune: Some(tune), .. } if tune.evolvable => {
                Some((item.name.as_str(), &tune.range))
            }
            _ => None,
        })
        .collect();
    for (key, value) in values {
        let range = declarations.get(key.as_str())
            .ok_or_else(|| OverlayError::UnknownTune(key.clone()))?;
        let matches = match (range, value) {
            (Range::Int { first, last }, TuneValue::Int(n)) => (first..=last).contains(&n),
            (Range::Text(choices), TuneValue::Text(text)) => choices.contains(text),
            _ => false,
        };
        if !matches {
            return Err(OverlayError::OutsideRange(key.clone()));
        }
    }
    Ok(())
}

fn hash(package: &str, closure: &str, values: &BTreeMap<String, TuneValue>) -> [u8; 32] {
    use std::fmt::Write as _;
    let mut canonical = String::from("ratio-tune-overlay/1\n");
    crate::json::quote(package, &mut canonical);
    crate::json::quote(closure, &mut canonical);
    canonical.push('{');
    for (key, value) in values {
        crate::json::quote(key, &mut canonical);
        canonical.push(':');
        match value {
            TuneValue::Int(number) => { let _ = write!(canonical, "{number}"); }
            TuneValue::Text(text) => crate::json::quote(text, &mut canonical),
        }
        canonical.push(',');
    }
    canonical.push('}');
    ratio_check::sha256(canonical.as_bytes())
}

fn json(value: &Value) -> Result<&Json, OverlayError> {
    match &value.repr {
        Repr::Json(data) => Ok(&data.node),
        _ => Err(OverlayError::InvalidDocument),
    }
}

fn json_text(value: &Value) -> Result<&str, OverlayError> {
    match json(value)? {
        Json::Str(text) => Ok(text.as_str()),
        _ => Err(OverlayError::InvalidDocument),
    }
}

fn members(value: &Value) -> Result<&[(Value, Value)], OverlayError> {
    match json(value)? {
        Json::Object(fields) => Ok(fields),
        _ => Err(OverlayError::InvalidDocument),
    }
}
