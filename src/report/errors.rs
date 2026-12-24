//! Read-only views of the errors in a finished [`Report`], kept apart from the
//! report type itself.

use super::Report;

/// Scanner errors that belong to one source file (parse failures), as
/// `(path, message)`: the scan is incomplete until that file parses or is excluded.
pub(crate) fn file_errors(report: &Report) -> impl Iterator<Item = (&str, &str)> {
    report
        .errors
        .iter()
        .filter_map(|error| match (&error.rule_id, &error.location) {
            (None, Some(location)) => Some((location.path.as_str(), error.message.as_str())),
            _ => None,
        })
}

/// Rule errors as `(rule_id, message)`: rules `smells check` reports as incomplete.
pub(crate) fn rule_errors(report: &Report) -> impl Iterator<Item = (&str, &str)> {
    report
        .errors
        .iter()
        .filter_map(|error| Some((error.rule_id.as_deref()?, error.message.as_str())))
}
