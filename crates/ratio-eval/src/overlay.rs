//! Load a bounded value overlay against an already checked and lowered package.

use std::collections::BTreeMap;

use ratio_check::tune::{Literal, MAX_LIST_CHOICES, Range};
use ratio_ir::{ItemKind, Package, Program, Type};

use crate::value::{Json, Repr, Value};

/// Maximum overlay JSON size in bytes.
pub const MAX_OVERLAY_BYTES: usize = 8 * 1024;

/// Exact identity of the code and an optional overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pin {
    pub closure_hash: [u8; 32],
    pub overlay_hash: Option<[u8; 32]>,
}

/// Scalar and bounded list data carried through the overlay channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TuneValue {
    Int(i64),
    Text(String),
    List(Vec<Literal>),
}

impl TuneValue {
    pub(crate) fn to_runtime_value(
        &self,
        heap: &crate::Heap,
        prepared: &crate::Prepared,
        ty: Option<u32>,
    ) -> Result<Value, crate::Fault> {
        let ty = ty.and_then(|id| prepared.types.get(id as usize));
        match self {
            Self::Int(value) => Ok(Value::int(*value)),
            Self::Text(value) => runtime_text(heap, prepared, ty, value),
            Self::List(items) => {
                let Some(Type::List(element)) = ty else {
                    return Err(crate::Fault::Invalid(
                        "invalid overlay list type".to_owned(),
                    ));
                };
                let element = prepared.types.get(*element as usize);
                let values = items
                    .iter()
                    .map(|item| match item {
                        Literal::Int(value) => Ok(Value::int(*value)),
                        Literal::Text(value) => runtime_text(heap, prepared, element, value),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Value::new_list(crate::List::from_vec(heap, values)?))
            }
        }
    }
}

fn runtime_text(
    heap: &crate::Heap,
    prepared: &crate::Prepared,
    ty: Option<&Type>,
    text: &str,
) -> Result<Value, crate::Fault> {
    let Some(Type::Enum(id, _)) = ty else {
        return Value::new_text(heap, text.to_owned());
    };
    let index = prepared
        .enums
        .get(*id as usize)
        .and_then(|definition| {
            definition
                .variants
                .iter()
                .position(|variant| variant.json.as_ref() == text)
        })
        .and_then(|index| u32::try_from(index).ok())
        .ok_or_else(|| crate::Fault::Invalid("invalid overlay enum value".to_owned()))?;
    Value::new_variant(heap, *id, index, prepared.variant_weight(*id, index), None)
}

/// An overlay selected by the host under its exact approved pin.
#[derive(Clone, Debug)]
pub struct ApprovedOverlay(Overlay);

impl ApprovedOverlay {
    /// Match a loaded overlay against the host's previously approved identity.
    ///
    /// # Errors
    ///
    /// Returns `ApprovalRequired` when the overlay's pin differs from `approved`.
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
    ///
    /// # Errors
    ///
    /// Returns an error if the document is oversized or malformed, the package or closure
    /// does not match, or a value violates its tune declaration.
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
            fields
                .iter()
                .find(|(key, _)| key.as_text() == Some(name))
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
            let value =
                read_value(value).ok_or_else(|| OverlayError::OutsideRange(key.to_owned()))?;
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
    #[must_use]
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
    #[must_use]
    pub fn package(&self) -> &str {
        &self.package
    }

    /// The exact pair to use for approval.
    #[must_use]
    pub fn pin(&self) -> Pin {
        self.pin
    }

    /// Validated data, keyed by package-local tune name.
    #[must_use]
    pub fn values(&self) -> &BTreeMap<String, TuneValue> {
        &self.values
    }
}

fn find_package<'a>(program: &'a Program, name: &str) -> Result<&'a Package, OverlayError> {
    program
        .packages
        .iter()
        .find(|package| package.name == name)
        .ok_or(OverlayError::PackageMismatch)
}

fn validate(
    program: &Program,
    package: &Package,
    values: &BTreeMap<String, TuneValue>,
) -> Result<(), OverlayError> {
    let declarations: BTreeMap<_, _> = package
        .modules
        .iter()
        .filter_map(|module| program.modules.get(*module as usize))
        .flat_map(|module| module.items.iter().flatten())
        .filter_map(|item| match &item.kind {
            ItemKind::Const {
                tune: Some(tune), ..
            } if tune.evolvable => Some((item.name.as_str(), &tune.range)),
            _ => None,
        })
        .collect();
    for (key, value) in values {
        let range = declarations
            .get(key.as_str())
            .ok_or_else(|| OverlayError::UnknownTune(key.clone()))?;
        let matches = match (range, value) {
            (Range::Int { first, last }, TuneValue::Int(n)) => (first..=last).contains(&n),
            (Range::Text(choices) | Range::Enum { choices, .. }, TuneValue::Text(text)) => {
                choices.contains(text)
            }
            (Range::List { choices, .. }, TuneValue::List(items)) => choices.contains(items),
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
            TuneValue::Int(number) => {
                let _ = write!(canonical, "{number}");
            }
            TuneValue::Text(text) => crate::json::quote(text, &mut canonical),
            TuneValue::List(items) => {
                canonical.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        canonical.push(',');
                    }
                    match item {
                        Literal::Int(number) => {
                            let _ = write!(canonical, "{number}");
                        }
                        Literal::Text(text) => crate::json::quote(text, &mut canonical),
                    }
                }
                canonical.push(']');
            }
        }
        canonical.push(',');
    }
    canonical.push('}');
    ratio_check::sha256(canonical.as_bytes())
}

fn read_value(value: &Value) -> Option<TuneValue> {
    match json(value).ok()? {
        Json::Int(value) => Some(TuneValue::Int(*value)),
        Json::Str(text) => Some(TuneValue::Text(text.as_str().to_owned())),
        Json::Array(_) => {
            let items = value.elements()?;
            if items.len() > MAX_LIST_CHOICES {
                return None;
            }
            items
                .iter()
                .map(|item| match json(item).ok()? {
                    Json::Int(value) => Some(Literal::Int(*value)),
                    Json::Str(text) => Some(Literal::Text(text.as_str().to_owned())),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .map(TuneValue::List)
        }
        _ => None,
    }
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
