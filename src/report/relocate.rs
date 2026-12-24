//! Display rewrite of a finished [`Report`] for scoped staged scans, kept apart
//! from the report type itself.

use super::Report;

/// Prefixes every repository path in `report` with `prefix` (a subproject folder
/// ending in `/`), so a scoped staged scan run from the repository root names files
/// the way that root sees them in the hook summary and Finding Log.
///
/// Everything that is matched by path moves together: finding locations and the
/// symbols built from them, the ratchet's legacy-review keys, error locations, and
/// the scanned scopes. A legacy finding therefore stays legacy after relocation.
pub(crate) fn relocate_for_display(report: &mut Report, prefix: &str) {
    if prefix.is_empty() {
        return;
    }
    let relocator = Relocator { prefix };
    for finding in &mut report.evidence.findings {
        relocator.finding(finding);
    }
    for error in &mut report.errors {
        if let Some(location) = &mut error.location {
            error.message = error.message.replacen(
                &format!(" {}:", location.path),
                &format!(" {prefix}{}:", location.path),
                1,
            );
            relocator.path(&mut location.path);
        }
    }
    if let Some(ratchet) = &mut report.ratchet {
        ratchet.legacy_review_keys = std::mem::take(&mut ratchet.legacy_review_keys)
            .into_iter()
            .map(|(rule, mut path, mut symbol)| {
                relocator.symbol(&mut symbol, &path);
                relocator.path(&mut path);
                (rule, path, symbol)
            })
            .collect();
    }
    report
        .scanned_files
        .iter_mut()
        .for_each(|path| relocator.path(path));
    for scope in &mut report.implementation_scopes {
        scope
            .source_files
            .iter_mut()
            .for_each(|path| relocator.path(path));
    }
}

struct Relocator<'a> {
    prefix: &'a str,
}

impl Relocator<'_> {
    fn path(&self, path: &mut String) {
        path.insert_str(0, self.prefix);
    }

    /// Symbols such as `src/lib.rs::big` start with their file's path; others
    /// (module paths, plain names) are left alone. Call before relocating `path`.
    fn symbol(&self, symbol: &mut String, path: &str) {
        let owned_by_path = symbol
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with("::"));
        if owned_by_path {
            symbol.insert_str(0, self.prefix);
        }
    }

    fn finding(&self, finding: &mut crate::report::model::Finding) {
        self.symbol(&mut finding.symbol, &finding.location.path);
        self.path(&mut finding.location.path);
        for (symbol, location) in finding
            .related_symbols
            .iter_mut()
            .zip(&mut finding.related_locations)
        {
            self.symbol(symbol, &location.path);
            self.path(&mut location.path);
        }
        if let Some(excerpt) = &mut finding.source_excerpt {
            self.path(&mut excerpt.path);
        }
        finding
            .related_source_excerpts
            .iter_mut()
            .for_each(|excerpt| self.path(&mut excerpt.path));
        if let Some(suppression) = &mut finding.suppression {
            self.path(&mut suppression.directive_location.path);
            self.path(&mut suppression.target_location.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Relocator;

    #[test]
    fn symbols_move_only_when_they_start_with_their_file_path() {
        let relocator = Relocator { prefix: "backend/" };
        let mut owned = "src/lib.rs::big".to_owned();
        relocator.symbol(&mut owned, "src/lib.rs");
        assert_eq!(owned, "backend/src/lib.rs::big");
        let mut module = "crate::lib::big".to_owned();
        relocator.symbol(&mut module, "src/lib.rs");
        assert_eq!(module, "crate::lib::big");
        let mut longer = "src/lib.rsx::big".to_owned();
        relocator.symbol(&mut longer, "src/lib.rs");
        assert_eq!(longer, "src/lib.rsx::big");
        let mut path = "src/lib.rs".to_owned();
        relocator.path(&mut path);
        assert_eq!(path, "backend/src/lib.rs");
    }
}
