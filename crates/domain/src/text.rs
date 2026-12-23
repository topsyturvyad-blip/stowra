use crate::Error;

const MAX_CHARS: usize = 100;

/// Trims typed text; blank becomes `None`.
pub(crate) fn optional(field: &'static str, value: &str) -> Result<Option<String>, Error> {
    let value = value.trim();
    if value.chars().count() > MAX_CHARS || value.chars().any(char::is_control) {
        return Err(Error::InvalidText { field });
    }
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

/// For codes people type, where case does not matter.
pub(crate) fn optional_upper(field: &'static str, value: &str) -> Result<Option<String>, Error> {
    Ok(optional(field, value)?.map(|s| s.to_uppercase()))
}

pub(crate) fn required(field: &'static str, value: &str) -> Result<String, Error> {
    optional(field, value)?.ok_or(Error::Required { field })
}
