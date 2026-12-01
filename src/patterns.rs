use crate::{
    metrics::{self, Counter},
    policy::Policy,
    report::{FindingRelations, Report},
    scan::{Facts, Function, syntax, without_variants},
    similarity::{DuplicateFamily, SimilarPair, duplicate_families, exact_jaccard_pairs},
};
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::result::Result;
use syn::{
    Block, Expr, ExprField, ExprMatch, FnArg, ItemFn, Lit, Member, Pat, Path, PathArguments, Stmt,
    Type,
    visit::{self, Visit},
};

fn parameter(policy: &Policy, id: &str, name: &str) -> u64 {
    policy.parameter(id, name)
}

fn raw(ty: &Type) -> bool {
    if let Type::Reference(ty) = ty {
        return raw(&ty.elem);
    }
    let Type::Path(ty) = ty else {
        return false;
    };
    if ty.qself.is_some()
        || ty
            .path
            .segments
            .iter()
            .any(|s| !matches!(s.arguments, PathArguments::None))
    {
        return false;
    }
    let name = ty
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::");
    matches!(
        name.as_str(),
        "bool"
            | "char"
            | "str"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "String"
            | "std::string::String"
            | "alloc::string::String"
    )
}

fn optional(ty: &Type) -> bool {
    let Type::Path(ty) = ty else {
        return false;
    };
    let name = ty
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::");
    ty.qself.is_none()
        && matches!(
            name.as_str(),
            "Option" | "std::option::Option" | "core::option::Option"
        )
        && matches!(ty.path.segments.last().map(|s|&s.arguments),Some(PathArguments::AngleBracketed(args)) if args.args.len()==1)
}

fn primitives(facts: &Facts, policy: &Policy, report: &mut Report) {
    let id = "rust.primitive_slots";
    if !policy.enabled(id) {
        return;
    }
    for slots in &facts.slots {
        let total = slots.types.len();
        if total == 0 {
            continue;
        }
        let raw = slots.types.iter().filter(|ty| raw(ty)).count();
        let count = parameter(policy, id, "minimum_raw_slots");
        let percent = parameter(policy, id, "minimum_share_percent");
        let matched =
            raw as u64 >= count && 100_u128 * raw as u128 >= u128::from(percent) * total as u128;
        report.finding(
            policy,
            id,
            &slots.symbol,
            &slots.location,
            "raw syntax slots and share",
            json!({"raw":raw,"total":total}),
            "count and share >=",
            json!({"minimum_raw_slots":count,"minimum_share_percent":percent}),
            matched,
            json!({"type_interpretation":"spelled_syntax_not_alias_or_type_resolution"}),
        );
    }
}

fn expression(body: &Block) -> Option<&Expr> {
    if body.stmts.len() != 1 {
        return None;
    }
    let Stmt::Expr(expr, _) = &body.stmts[0] else {
        return None;
    };
    if let Expr::Return(expr) = expr {
        expr.expr.as_deref()
    } else {
        Some(expr)
    }
}

fn identifier(expr: &Expr) -> Option<String> {
    if let Expr::Path(path) = expr
        && path.qself.is_none()
    {
        return path.path.get_ident().map(ToString::to_string);
    }
    None
}

fn self_field(expr: &Expr) -> Option<String> {
    let Expr::Field(field) = expr else {
        return None;
    };
    self_field_access(field)
}

fn self_field_access(field: &ExprField) -> Option<String> {
    if identifier(&field.base).as_deref() != Some("self") {
        return None;
    }
    Some(match &field.member {
        Member::Named(name) => name.to_string(),
        Member::Unnamed(index) => index.index.to_string(),
    })
}

fn arguments(function: &Function) -> Option<Vec<String>> {
    function
        .signature
        .inputs
        .iter()
        .filter_map(|arg| {
            if let FnArg::Typed(arg) = arg {
                Some(arg)
            } else {
                None
            }
        })
        .map(|arg| {
            if let Pat::Ident(name) = arg.pat.as_ref()
                && name.subpat.is_none()
            {
                return Some(name.ident.to_string());
            }
            None
        })
        .collect()
}

fn accessor(function: &Function) -> bool {
    if function.signature.receiver().is_none() {
        return false;
    }
    let Some(expr) = function.body.as_ref().and_then(expression) else {
        return false;
    };
    if self_field(expr).is_some() {
        return true;
    }
    if let Expr::Reference(expr) = expr {
        return self_field(&expr.expr).is_some();
    }
    if let Expr::Assign(assign) = expr {
        return self_field(&assign.left).is_some()
            && arguments(function).is_some_and(|args| {
                args.len() == 1 && identifier(&assign.right).is_some_and(|name| name == args[0])
            });
    }
    false
}

fn forwarding(function: &Function) -> bool {
    if function.signature.receiver().is_none() {
        return false;
    }
    let Some(expr) = function.body.as_ref().and_then(expression) else {
        return false;
    };
    let (args, skip) = match expr {
        Expr::MethodCall(call) if self_field(&call.receiver).is_some() => (&call.args, 0),
        Expr::Call(call)
            if matches!(call.func.as_ref(), Expr::Path(_))
                && call.args.first().is_some_and(|argument| {
                    self_field(argument).is_some()
                        || matches!(argument, Expr::Reference(reference) if self_field(&reference.expr).is_some())
                }) =>
        {
            (&call.args, 1)
        }
        _ => return false,
    };
    let Some(parameters) = arguments(function) else {
        return false;
    };
    let passed: Option<Vec<_>> = args.iter().skip(skip).map(identifier).collect();
    passed == Some(parameters)
}

fn forwarding_applicable(enabled: bool, receiver_count: usize) -> bool {
    enabled && receiver_count > 0
}

fn temporary_fields_applicable(enabled: bool, is_enum: bool, receiver_count: usize) -> bool {
    enabled && !is_enum && receiver_count > 0
}

fn comment_body_line_total(code_lines: usize, comment_lines: usize) -> usize {
    code_lines.saturating_add(comment_lines)
}

fn comment_share_applicable(has_body: bool, total_lines: usize) -> bool {
    has_body && total_lines > 0
}

#[derive(Default)]
struct FieldUses {
    fields: BTreeSet<String>,
}
impl<'ast> Visit<'ast> for FieldUses {
    fn visit_expr_field(&mut self, expr: &'ast ExprField) {
        if let Some(field) = self_field_access(expr) {
            self.fields.insert(field);
        }
        visit::visit_expr_field(self, expr);
    }
    fn visit_item_fn(&mut self, _: &'ast ItemFn) {}
}

struct TypeMetrics<'a> {
    functions: Vec<&'a Function>,
    receivers: Vec<&'a Function>,
    operations: usize,
    lines: usize,
}

fn type_metrics<'a>(ty: &crate::scan::TypeFacts, facts: &'a Facts) -> TypeMetrics<'a> {
    let functions: Vec<_> = ty
        .functions
        .iter()
        .map(|index| &facts.functions[*index])
        .collect();
    let receivers = functions
        .iter()
        .copied()
        .filter(|function| function.signature.receiver().is_some())
        .collect();
    TypeMetrics {
        operations: functions
            .iter()
            .filter(|function| !accessor(function))
            .count(),
        lines: functions.iter().map(|function| function.lines).sum(),
        functions,
        receivers,
    }
}

fn data_class(
    symbol: &str,
    ty: &crate::scan::TypeFacts,
    metrics: &TypeMetrics<'_>,
    policy: &Policy,
    report: &mut Report,
) {
    let id = "rust.data_class";
    if !policy.enabled(id) {
        return;
    }
    let minimum = parameter(policy, id, "minimum_fields");
    let maximum = parameter(policy, id, "maximum_operations");
    report.finding(
        policy,
        id,
        symbol,
        &ty.location,
        "fields and non-accessor operations",
        json!({"fields":ty.field_count,"operations":metrics.operations}),
        "fields >= and operations <=",
        json!({"minimum_fields":minimum,"maximum_operations":maximum}),
        ty.field_count as u64 >= minimum && metrics.operations as u64 <= maximum,
        json!({"accessor_definition":"strict_source_shape","enum_fields":"maximum_per_variant"}),
    );
}

fn lazy_class(
    symbol: &str,
    ty: &crate::scan::TypeFacts,
    metrics: &TypeMetrics<'_>,
    policy: &Policy,
    report: &mut Report,
) {
    let id = "rust.lazy_class";
    // An enum's variants are its content: a closed value set is not an
    // abstraction that fails to earn its keep. A test-only type is a fixture or
    // test double built for one test, not a production abstraction.
    if !policy.enabled(id) || ty.is_enum || ty.test {
        return;
    }
    let fields = parameter(policy, id, "maximum_fields");
    let count = parameter(policy, id, "maximum_functions");
    let code = parameter(policy, id, "maximum_lines");
    report.finding(
        policy,
        id,
        symbol,
        &ty.location,
        "fields/functions/code lines",
        json!({"fields":ty.field_count,"functions":metrics.functions.len(),"lines":metrics.lines}),
        "all <=",
        json!({"maximum_fields":fields,"maximum_functions":count,"maximum_lines":code}),
        ty.field_count as u64 <= fields
            && metrics.functions.len() as u64 <= count
            && metrics.lines as u64 <= code,
        json!({"scope":"source_authored_members"}),
    );
}

fn forwarding_share(
    symbol: &str,
    ty: &crate::scan::TypeFacts,
    metrics: &TypeMetrics<'_>,
    policy: &Policy,
    report: &mut Report,
) {
    let id = "rust.forwarding_share";
    if !forwarding_applicable(policy.enabled(id), metrics.receivers.len()) {
        return;
    }
    let forward = metrics
        .receivers
        .iter()
        .filter(|function| forwarding(function))
        .count();
    let minimum = parameter(policy, id, "minimum_methods");
    let share = parameter(policy, id, "minimum_share_percent");
    report.finding(
        policy,
        id,
        symbol,
        &ty.location,
        "syntactic forwarding share",
        json!({"forwarding":forward,"methods":metrics.receivers.len()}),
        "methods and share >=",
        json!({"minimum_methods":minimum,"minimum_share_percent":share}),
        metrics.receivers.len() as u64 >= minimum
            && 100_u128 * forward as u128 >= u128::from(share) * metrics.receivers.len() as u128,
        json!({"resolved_type_equivalence":"not_checked"}),
    );
}

fn field_uses(function: &Function) -> BTreeSet<String> {
    let mut used = FieldUses::default();
    if let Some(body) = &function.body {
        used.visit_block(body);
    }
    used.fields
}

fn temporary_fields(
    symbol: &str,
    ty: &crate::scan::TypeFacts,
    metrics: &TypeMetrics<'_>,
    policy: &Policy,
    report: &mut Report,
) {
    let id = "rust.temporary_fields";
    if !temporary_fields_applicable(policy.enabled(id), ty.is_enum, metrics.receivers.len()) {
        return;
    }
    let uses: Vec<_> = metrics.receivers.iter().map(|f| field_uses(f)).collect();
    let maximum = parameter(policy, id, "maximum_use_percent");
    let min_methods = parameter(policy, id, "minimum_methods");
    let min_fields = parameter(policy, id, "minimum_fields");
    let fields: Vec<_> = ty
        .fields
        .iter()
        .filter(|(_, ty)| optional(ty))
        .map(|(name, _)| {
            let count = uses.iter().filter(|used| used.contains(name)).count();
            (name, count)
        })
        .filter(|(_, count)| {
            100_u128 * (*count as u128) <= u128::from(maximum) * metrics.receivers.len() as u128
        })
        .collect();
    report.finding(policy,id,symbol,&ty.location,"low-use optional syntax fields",json!({"fields":fields.len(),"methods":metrics.receivers.len()}),"field/method minima and use <=",
        json!({"minimum_fields":min_fields,"minimum_methods":min_methods,"maximum_use_percent":maximum}),fields.len() as u64>=min_fields && metrics.receivers.len() as u64>=min_methods,
        json!({"field_use_counts":fields,"option_interpretation":"spelled_syntax","access_scope":"direct_receiver_projections"}));
}

fn types(facts: &Facts, policy: &Policy, report: &mut Report) {
    for (symbol, ty) in &facts.types {
        let metrics = type_metrics(ty, facts);
        data_class(symbol, ty, &metrics, policy, report);
        lazy_class(symbol, ty, &metrics, policy, report);
        forwarding_share(symbol, ty, &metrics, policy, report);
        temporary_fields(symbol, ty, &metrics, policy, report);
    }
}

fn comments(facts: &Facts, policy: &Policy, report: &mut Report) {
    let id = "rust.comment_share";
    if !policy.enabled(id) {
        return;
    }
    for function in &facts.functions {
        let total = comment_body_line_total(function.lines, function.comments);
        if !comment_share_applicable(function.body.is_some(), total) {
            continue;
        }
        let code = parameter(policy, id, "minimum_code_lines");
        let share = parameter(policy, id, "minimum_share_percent");
        report.finding(
            policy,
            id,
            &function.symbol,
            &function.location,
            "ordinary comment-only body-line share",
            json!({"comment_lines":function.comments,"code_lines":function.lines}),
            "code minimum and share >=",
            json!({"minimum_code_lines":code,"minimum_share_percent":share}),
            function.lines as u64 >= code
                && 100_u128 * function.comments as u128 >= u128::from(share) * total as u128,
            json!({"denominator":total,"doc_comments":"excluded"}),
        );
    }
}

pub(crate) fn combinations(
    slots: &[(String, String)],
    k: usize,
    start: usize,
    chosen: &mut Vec<(String, String)>,
    groups: &mut Vec<Vec<(String, String)>>,
    remaining: &mut usize,
) -> Result<(), String> {
    if chosen.len() == k {
        if *remaining == 0 {
            return Err("maximum_group_combinations budget exceeded".into());
        }
        *remaining -= 1;
        groups.push(chosen.clone());
        return Ok(());
    }
    let needed = k - chosen.len();
    if needed > slots.len().saturating_sub(start) {
        return Ok(());
    }
    for index in start..=slots.len() - needed {
        chosen.push(slots[index].clone());
        combinations(slots, k, index + 1, chosen, groups, remaining)?;
        chosen.pop();
    }
    Ok(())
}

type Slot = (String, String);

/// Supported `size`-slot groups keyed by their closure: the complete slot set
/// shared by exactly the same supporting populations, so one clump is one group.
pub(crate) fn closed_slot_groups(
    populations: &[(usize, Vec<Slot>)],
    size: usize,
    minimum: u64,
    remaining: &mut usize,
) -> Result<BTreeMap<Vec<Slot>, BTreeSet<usize>>, String> {
    // A group can only reach `minimum` supporters through slots that do, so rarer
    // slots are dropped before enumerating; wide declarations stay within budget.
    let mut frequency: BTreeMap<&Slot, u64> = BTreeMap::new();
    for slot in populations.iter().flat_map(|(_, slots)| slots) {
        *frequency.entry(slot).or_default() += 1;
    }
    // Declarations with the same frequent slots, such as overloads or the HTTP
    // method shortcuts of a router, enumerate their groups once.
    let mut by_slots: BTreeMap<Vec<Slot>, Vec<usize>> = BTreeMap::new();
    for (index, slots) in populations {
        let frequent: Vec<Slot> = slots
            .iter()
            .filter(|slot| frequency[slot] >= minimum)
            .cloned()
            .collect();
        by_slots.entry(frequent).or_default().push(*index);
    }
    let mut supports: BTreeMap<Vec<Slot>, BTreeSet<usize>> = BTreeMap::new();
    for (frequent, indices) in by_slots {
        let mut groups = Vec::new();
        combinations(&frequent, size, 0, &mut Vec::new(), &mut groups, remaining)?;
        for group in groups {
            supports.entry(group).or_default().extend(&indices);
        }
    }
    let slots_by_index: BTreeMap<_, BTreeSet<_>> = populations
        .iter()
        .map(|(index, slots)| (*index, slots.iter().collect()))
        .collect();
    let mut closed = BTreeMap::new();
    for support in supports.into_values() {
        if (support.len() as u64) < minimum {
            continue;
        }
        let closure = support
            .iter()
            .map(|index| &slots_by_index[index])
            .fold(None::<BTreeSet<&Slot>>, |shared, slots| {
                Some(shared.map_or_else(|| slots.clone(), |shared| &shared & slots))
            })
            .unwrap_or_default();
        closed.insert(closure.into_iter().cloned().collect(), support);
    }
    Ok(closed)
}

fn clumps(facts: &Facts, policy: &Policy, report: &mut Report) {
    let id = "rust.data_clumps";
    if !policy.enabled(id) {
        return;
    }
    let size = parameter(policy, id, "minimum_group_size");
    let minimum = parameter(policy, id, "minimum_declarations");
    let mut remaining = policy.limits.maximum_group_combinations;
    let mut declarations = BTreeSet::new();
    let mut populations = Vec::new();
    for (index, slots) in facts.slots.iter().enumerate() {
        if !declarations.insert((
            &slots.location.path,
            slots.location.line,
            slots.location.column,
        )) {
            continue;
        }
        let named: Vec<_> = slots
            .named
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if (named.len() as u64) >= size {
            populations.push((index, named));
        }
    }
    let groups = match closed_slot_groups(
        &populations,
        usize::try_from(size).unwrap_or(usize::MAX),
        minimum,
        &mut remaining,
    ) {
        Ok(groups) => groups,
        Err(error) => {
            report.error(error);
            return;
        }
    };
    for (group, support) in groups {
        let mut populations: Vec<_> = support.into_iter().map(|i| &facts.slots[i]).collect();
        // A function that builds a struct declaring the group, such as its
        // constructor, passes the struct's fields along rather than repeating them.
        let declared: BTreeSet<&str> = populations
            .iter()
            .filter_map(|slots| slots.declares.as_deref())
            .collect();
        populations.retain(|slots| {
            !slots
                .returns
                .as_deref()
                .is_some_and(|built| declared.contains(built))
        });
        if (populations.len() as u64) < minimum {
            continue;
        }
        let first = populations[0];
        report.finding_with_relations(policy,id,&first.symbol,&first.location,"repeated named syntax group",json!({"slots":group.len(),"declarations":populations.len()}),"both >=",
            json!({"minimum_group_size":size,"minimum_declarations":minimum}),true,
            FindingRelations {
                evidence: json!({"slots":group,"supporting_symbols":populations.iter().map(|s|&s.symbol).collect::<Vec<_>>(),"type_interpretation":"exact_syntax"}),
                symbols: populations
                    .iter()
                    .skip(1)
                    .map(|slots| slots.symbol.clone())
                    .collect(),
                locations: populations
                    .iter()
                    .skip(1)
                    .map(|slots| slots.location.clone())
                    .collect(),
            },
        );
    }
}

fn rust_keyword(name: &str) -> bool {
    matches!(
        name,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "else"
            | "enum"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "yield"
    )
}

fn simple_literal_tag(literal: &Lit) -> Option<&'static str> {
    match literal {
        Lit::Str(_) => Some("str"),
        Lit::ByteStr(_) => Some("bytes"),
        Lit::CStr(_) => Some("cstr"),
        Lit::Char(_) => Some("char"),
        Lit::Byte(_) => Some("byte"),
        _ => None,
    }
}

fn numeric_literal_tag(literal: &Lit) -> Option<String> {
    match literal {
        Lit::Int(value) => Some(format!("int:{}", value.suffix())),
        Lit::Float(value) => Some(format!("float:{}", value.suffix())),
        _ => None,
    }
}

fn literal_tag(literal: &proc_macro2::Literal) -> String {
    let Ok(literal) = syn::parse_str::<Lit>(&literal.to_string()) else {
        return "other".into();
    };
    simple_literal_tag(&literal)
        .map(str::to_string)
        .or_else(|| numeric_literal_tag(&literal))
        .unwrap_or_else(|| "other".into())
}

fn normalize_token(token: TokenTree, result: &mut Vec<String>) {
    match token {
        TokenTree::Group(group) => {
            result.push(format!("open:{:?}", group.delimiter()));
            normalized(group.stream(), result);
            result.push(format!("close:{:?}", group.delimiter()));
        }
        TokenTree::Punct(punct) => result.push(format!("punct:{}", punct.as_char())),
        TokenTree::Ident(ident) => {
            let name = ident.to_string();
            result.push(if rust_keyword(&name) {
                format!("keyword:{name}")
            } else {
                "identifier".into()
            });
        }
        TokenTree::Literal(literal) => result.push(format!("literal:{}", literal_tag(&literal))),
    }
}

fn normalized(stream: TokenStream, result: &mut Vec<String>) {
    for token in stream {
        normalize_token(token, result);
    }
}

fn normalized_tokens(function: &Function) -> Vec<String> {
    let mut tokens = vec![];
    if let Some(body) = &function.body {
        for stmt in &body.stmts {
            normalized(stmt.to_token_stream(), &mut tokens);
        }
    }
    tokens
}

/// The type spelled as `Self`: an owner's own unqualified name names the same
/// type, so `Result<Separator>` in `impl Separator` and `Result<Self>` are one
/// interface. A path such as `mio::net::Separator` names another type.
fn owned_as_self(text: &str, owner: Option<&str>) -> String {
    let Some(owner) = owner.filter(|owner| !owner.is_empty()) else {
        return text.to_string();
    };
    let mut result = String::with_capacity(text.len());
    let mut word = String::new();
    for character in text.chars().chain([' ']) {
        if character.is_alphanumeric() || character == '_' {
            word.push(character);
            continue;
        }
        let qualified = result.trim_end().ends_with("::");
        result.push_str(if word == owner && !qualified {
            "Self"
        } else {
            &word
        });
        word.clear();
        result.push(character);
    }
    result.pop();
    result
}

fn interface(function: &Function) -> String {
    let signature = &function.signature;
    let owner = function.owner.as_deref().map(without_variants);
    let owner = owner.as_deref().and_then(|owner| owner.rsplit("::").next());
    let types: Vec<_> = signature
        .inputs
        .iter()
        .map(|input| match input {
            FnArg::Receiver(receiver) => syntax(receiver),
            FnArg::Typed(input) => owned_as_self(&syntax(&input.ty), owner),
        })
        .collect();
    format!(
        "{}|{:?}|{}|{}|{}|{}|{}|{}|{}|{}",
        signature.ident,
        types,
        owned_as_self(&syntax(&signature.output), owner),
        syntax(&signature.generics),
        syntax(&signature.generics.where_clause),
        syntax(&signature.asyncness),
        syntax(&signature.constness),
        syntax(&signature.unsafety),
        syntax(&signature.abi),
        syntax(&signature.variadic)
    )
}

fn duplicate_functions(facts: &Facts) -> Vec<&Function> {
    let mut declarations = BTreeSet::new();
    facts
        .functions
        .iter()
        .filter(|function| function.body.is_some())
        .filter(|function| {
            declarations.insert((
                &function.location.path,
                function.location.line,
                function.location.column,
            ))
        })
        .collect()
}

fn overlapping_bodies(first: &Function, second: &Function) -> bool {
    first.location.path == second.location.path
        && matches!(
            (first.body_bytes, second.body_bytes),
            (Some((first_start, first_end)), Some((second_start, second_end)))
                if first_start < second_end && second_start < first_end
        )
}

fn duplicate_thresholds(policy: &Policy) -> Option<(u64, u64)> {
    ["rust.duplicate_functions", "rust.alternative_interfaces"]
        .into_iter()
        .filter(|id| policy.enabled(id))
        .map(|id| {
            (
                parameter(policy, id, "minimum_tokens"),
                parameter(policy, id, "minimum_similarity_basis_points"),
            )
        })
        .reduce(|left, right| (left.0.min(right.0), left.1.min(right.1)))
}

/// A method from `impl Trait for Type`, whose symbol carries the trait as
/// `Type[Trait]::name` (cfg variant markers removed): the trait already fixes its
/// name and signature, so it shares an interface rather than offering an alternative.
fn trait_impl_method(function: &Function) -> bool {
    let symbol = without_variants(&function.symbol);
    symbol
        .strip_suffix(&function.signature.ident.to_string())
        .and_then(|owner| owner.strip_suffix("::"))
        .is_some_and(|owner| owner.ends_with(']'))
}

/// Declarations sharing one qualified symbol, possibly in different
/// configuration variants of a module, are mutually exclusive cfg
/// alternatives, so only one of them is ever compiled.
fn duplicate_rule_applies(
    id: &str,
    alternative: &str,
    first: &Function,
    second: &Function,
) -> bool {
    let owner = |function: &Function| function.owner.as_deref().map(without_variants);
    without_variants(&first.symbol) != without_variants(&second.symbol)
        && (id != alternative
            || (first.owner.is_some()
                && second.owner.is_some()
                && owner(first) != owner(second)
                && !trait_impl_method(first)
                && !trait_impl_method(second)
                && interface(first) != interface(second)))
}

fn pair_meets_rule(policy: &Policy, id: &str, tokens: [usize; 2], pair: &SimilarPair) -> bool {
    let minimum = parameter(policy, id, "minimum_tokens");
    let similarity = parameter(policy, id, "minimum_similarity_basis_points");
    tokens[0] as u64 >= minimum
        && tokens[1] as u64 >= minimum
        && pair.intersection as u128 * 10_000 >= u128::from(similarity) * pair.union as u128
}

fn report_duplicate_family(
    policy: &Policy,
    id: &str,
    functions: &[&Function],
    token_lists: &[Vec<String>],
    family: &DuplicateFamily,
    report: &mut Report,
) {
    let mut members = family.members.clone();
    members.sort_by(|left, right| functions[*left].symbol.cmp(&functions[*right].symbol));
    let anchor = functions[members[0]];
    let others = &members[1..];
    let test_code = members.iter().all(|index| functions[*index].test);
    let evaluation = crate::evidence_evaluators::Evaluation {
        metric: "normalized 4-token multiset Jaccard",
        observed: json!({"intersection":family.intersection,"union":family.union}),
        comparison: ">=",
        threshold: json!({"minimum_similarity_basis_points":parameter(policy, id, "minimum_similarity_basis_points"),"minimum_tokens":parameter(policy, id, "minimum_tokens")}),
        matched: true,
    };
    report.evaluated_finding(policy, id, (&anchor.symbol, &anchor.location), evaluation,
        FindingRelations {
            evidence: json!({"family_size":members.len(),"pairs":family.pairs,"token_counts":members.iter().map(|index| token_lists[*index].len()).collect::<Vec<_>>(),"test_code":test_code,"normalization":"syntax_tokens_v1_not_semantic_equivalence"}),
            symbols: others.iter().map(|index| functions[*index].symbol.clone()).collect(),
            locations: others.iter().map(|index| functions[*index].location.clone()).collect(),
        },
        test_code.then_some(crate::core::test_suite::TEST_CODE_ADVISORY));
}

fn duplicates(facts: &Facts, policy: &Policy, report: &mut Report) {
    let Some((minimum, similarity)) = duplicate_thresholds(policy) else {
        return;
    };
    let functions = duplicate_functions(facts);
    let token_lists = functions
        .iter()
        .map(|function| normalized_tokens(function))
        .collect::<Vec<_>>();
    metrics::add(
        Counter::NormalizedTokens,
        token_lists.iter().map(Vec::len).sum(),
    );
    let pairs = exact_jaccard_pairs(
        &token_lists,
        minimum,
        similarity,
        policy.limits.maximum_pairs,
        |left, right| overlapping_bodies(functions[left], functions[right]),
    );
    let pairs = match pairs {
        Ok(pairs) => pairs,
        Err(error) => {
            for rule_id in ["rust.duplicate_functions", "rust.alternative_interfaces"] {
                if policy.enabled(rule_id) {
                    report.rule_error(rule_id, &error);
                }
            }
            return;
        }
    };
    for id in ["rust.duplicate_functions", "rust.alternative_interfaces"] {
        if !policy.enabled(id) {
            continue;
        }
        let passing = pairs.iter().filter(|pair| {
            let (left, right) = (functions[pair.left], functions[pair.right]);
            duplicate_rule_applies(id, "rust.alternative_interfaces", left, right)
                && pair_meets_rule(
                    policy,
                    id,
                    [token_lists[pair.left].len(), token_lists[pair.right].len()],
                    pair,
                )
        });
        for family in duplicate_families(passing) {
            report_duplicate_family(policy, id, &functions, &token_lists, &family, report);
        }
    }
}

fn variant_path(pattern: &Pat) -> Option<&Path> {
    match pattern {
        Pat::Path(p) => Some(&p.path),
        Pat::Struct(p) => Some(&p.path),
        Pat::TupleStruct(p) => Some(&p.path),
        _ => None,
    }
}

fn push_variant_path(path: &Path, paths: &mut Vec<(Vec<String>, String)>) {
    let mut segments: Vec<_> = path.segments.iter().map(|s| s.ident.to_string()).collect();
    if segments.len() > 1 {
        let variant = segments.pop().expect("qualified path has a variant");
        paths.push((segments, variant));
    }
}

fn variant_paths(pattern: &Pat, paths: &mut Vec<(Vec<String>, String)>) {
    if let Pat::Or(pattern) = pattern {
        for case in &pattern.cases {
            variant_paths(case, paths);
        }
    } else if let Some(path) = variant_path(pattern) {
        push_variant_path(path, paths);
    }
}

struct Matches<'a> {
    facts: &'a Facts,
    module: &'a str,
    function_owner: Option<&'a str>,
    minimum: u64,
    owners: BTreeSet<String>,
}
impl<'ast> Visit<'ast> for Matches<'_> {
    fn visit_expr_match(&mut self, expr: &'ast ExprMatch) {
        if expr.arms.len() as u64 >= self.minimum {
            let mut paths = vec![];
            for arm in &expr.arms {
                variant_paths(&arm.pat, &mut paths);
            }
            let owners: Option<Vec<_>> = paths
                .iter()
                .map(|(path, variant)| {
                    let owner = if path.len() == 1 && path[0] == "Self" {
                        self.function_owner.map(str::to_owned)
                    } else {
                        self.facts.resolve(path, self.module, 0).ok().flatten()
                    }?;
                    self.facts
                        .types
                        .get(&owner)
                        .filter(|ty| ty.is_enum && ty.variants.contains(variant))
                        .map(|_| owner)
                })
                .collect();
            if let Some(owners) = owners {
                let owners: BTreeSet<_> = owners.into_iter().collect();
                if owners.len() == 1 {
                    let owner = owners
                        .into_iter()
                        .next()
                        .expect("the owner set has exactly one entry");
                    if self.facts.types[&owner].is_enum {
                        self.owners.insert(owner);
                    }
                }
            }
        }
        visit::visit_expr_match(self, expr);
    }
    fn visit_item_fn(&mut self, _: &'ast ItemFn) {}
}

fn dispatch(facts: &Facts, policy: &Policy, report: &mut Report) {
    let id = "rust.repeated_dispatch";
    if !policy.enabled(id) {
        return;
    }
    let mut groups: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (index, function) in facts.functions.iter().enumerate() {
        let mut matches = Matches {
            facts,
            module: &function.module,
            function_owner: function.owner.as_deref(),
            minimum: parameter(policy, id, "minimum_arms"),
            owners: BTreeSet::new(),
        };
        if let Some(body) = &function.body {
            matches.visit_block(body);
        }
        for owner in matches.owners {
            groups.entry(owner).or_default().insert(index);
        }
    }
    let sites = parameter(policy, id, "minimum_sites");
    let arms = parameter(policy, id, "minimum_arms");
    for (owner, support) in groups {
        let callables: Vec<_> = support.iter().map(|i| &facts.functions[*i]).collect();
        let first = callables[0];
        report.finding_with_relations(policy,id,&owner,&first.location,"distinct named callable dispatch sites",json!(support.len()),">=",json!(sites),support.len() as u64>=sites,
            FindingRelations {
                evidence: json!({"minimum_arms":arms,"callables":callables.iter().map(|function|&function.symbol).collect::<Vec<_>>(),"scope":"resolved_local_enum_variant_patterns_not_scrutinee_type_inference"}),
                symbols: callables
                    .iter()
                    .skip(1)
                    .map(|function| function.symbol.clone())
                    .collect(),
                locations: callables
                    .iter()
                    .skip(1)
                    .map(|function| function.location.clone())
                    .collect(),
            },
        );
    }
}

pub(crate) fn check(facts: &Facts, policy: &Policy, report: &mut Report) {
    primitives(facts, policy, report);
    types(facts, policy, report);
    comments(facts, policy, report);
    clumps(facts, policy, report);
    duplicates(facts, policy, report);
    dispatch(facts, policy, report);
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::ImplItemFn;

    fn method(source: &str) -> Function {
        let method: ImplItemFn = syn::parse_str(source).unwrap();
        Function {
            symbol: method.sig.ident.to_string(),
            module: "crate".into(),
            location: crate::report::Location {
                path: "src/lib.rs".into(),
                line: 1,
                column: 1,
            },
            signature: method.sig,
            body: Some(method.block),
            body_bytes: None,
            owner: Some("Service".into()),
            lines: 1,
            comments: 0,
            test: false,
        }
    }

    #[test]
    fn cfg_alternatives_with_one_symbol_are_not_duplicates() {
        let unix = method("fn hidden(&self) -> bool { true }");
        let windows = method("fn hidden(&self) -> bool { true }");
        let mut other = method("fn shown(&self) -> bool { true }");
        let id = "rust.duplicate_functions";
        assert!(!duplicate_rule_applies(
            id,
            "rust.alternative_interfaces",
            &unix,
            &windows
        ));
        assert!(duplicate_rule_applies(
            id,
            "rust.alternative_interfaces",
            &unix,
            &other
        ));
        other.owner = Some("Other".into());
        assert!(duplicate_rule_applies(
            "rust.alternative_interfaces",
            "rust.alternative_interfaces",
            &unix,
            &other
        ));

        let mut variant = method("fn hidden(&self) -> bool { true }");
        variant.symbol = "crate::imp [cfg variant 2]::Service::hidden".into();
        variant.owner = Some("crate::imp [cfg variant 2]::Service".into());
        let mut canonical = method("fn hidden(&self) -> bool { true }");
        canonical.symbol = "crate::imp::Service::hidden".into();
        canonical.owner = Some("crate::imp::Service".into());
        for id in ["rust.duplicate_functions", "rust.alternative_interfaces"] {
            assert!(!duplicate_rule_applies(
                id,
                "rust.alternative_interfaces",
                &canonical,
                &variant
            ));
        }
        variant.symbol = "crate::imp [cfg variant 2]::Service::shown".into();
        assert!(!duplicate_rule_applies(
            "rust.alternative_interfaces",
            "rust.alternative_interfaces",
            &canonical,
            &variant
        ));
    }

    #[test]
    fn owner_names_compare_as_self_in_interfaces() {
        let alternative = "rust.alternative_interfaces";
        let mut context =
            method("fn new(raw: &OsStr) -> Result<ContextSeparator> { Ok(parse(raw, 1)) }");
        context.symbol = "crate::ContextSeparator::new".into();
        context.owner = Some("crate::ContextSeparator".into());
        let mut field =
            method("fn new(raw: &OsStr) -> Result<FieldSeparator> { Ok(parse(raw, 2)) }");
        field.symbol = "crate::imp [cfg variant 2]::FieldSeparator::new".into();
        field.owner = Some("crate::imp [cfg variant 2]::FieldSeparator".into());
        assert!(!duplicate_rule_applies(
            alternative,
            alternative,
            &context,
            &field
        ));
        assert_eq!(
            owned_as_self(
                "Result < FieldSeparatorX , FieldSeparator >",
                Some("FieldSeparator")
            ),
            "Result < FieldSeparatorX , Self >"
        );
        assert_eq!(
            owned_as_self(
                "mio :: net :: TcpStream , net::TcpStream , TcpStream",
                Some("TcpStream")
            ),
            "mio :: net :: TcpStream , net::TcpStream , Self"
        );
        assert_eq!(owned_as_self("& Separator", None), "& Separator");
        assert_eq!(owned_as_self("& Separator", Some("")), "& Separator");

        let mut other = method("fn new(raw: &OsStr) -> Result<Other> { Ok(parse(raw, 3)) }");
        other.symbol = "crate::Field::new".into();
        other.owner = Some("crate::Field".into());
        assert!(duplicate_rule_applies(
            alternative,
            alternative,
            &context,
            &other
        ));
        let mut taking = method("fn new(raw: ContextSeparator) -> Result<Self> { Ok(raw) }");
        taking.symbol = "crate::Taking::new".into();
        taking.owner = Some("crate::Taking".into());
        let mut own = method("fn new(raw: Taking) -> Result<Self> { Ok(raw) }");
        own.symbol = "crate::ContextSeparator::new".into();
        own.owner = Some("crate::ContextSeparator".into());
        assert!(duplicate_rule_applies(
            alternative,
            alternative,
            &taking,
            &own
        ));
        let mut tcp = method("fn wrap(io: mio::net::TcpStream) -> Self { Self::new(io, 1) }");
        tcp.symbol = "crate::TcpStream::wrap".into();
        tcp.owner = Some("crate::TcpStream".into());
        let mut unix = method("fn wrap(io: mio::net::UnixStream) -> Self { Self::new(io, 2) }");
        unix.symbol = "crate::UnixStream::wrap".into();
        unix.owner = Some("crate::UnixStream".into());
        assert!(duplicate_rule_applies(
            alternative,
            alternative,
            &tcp,
            &unix
        ));
    }

    #[test]
    fn trait_impl_methods_never_pair_as_alternative_interfaces() {
        let alternative = "rust.alternative_interfaces";
        let mut stream = method("fn poll_next(&mut self) -> bool { self.inner.poll(1) }");
        stream.symbol = "crate::Field[Stream]::poll_next".into();
        let mut sink = method("fn poll_flush(&mut self) -> bool { self.inner.poll(2) }");
        sink.symbol = "crate::Socket[Sink < Message >]::poll_flush".into();
        sink.owner = Some("crate::Socket".into());
        assert!(trait_impl_method(&stream));
        assert!(!duplicate_rule_applies(
            alternative,
            alternative,
            &stream,
            &sink
        ));
        assert!(duplicate_rule_applies(
            "rust.duplicate_functions",
            alternative,
            &stream,
            &sink
        ));

        let mut inherent = method("fn poll_flush(&mut self) -> bool { self.inner.poll(2) }");
        inherent.symbol = "crate::imp [cfg variant 2]::Socket::poll_flush".into();
        inherent.owner = Some("crate::imp [cfg variant 2]::Socket".into());
        let mut other = method("fn poll_close(&mut self) -> bool { self.inner.poll(3) }");
        other.symbol = "crate::Other::poll_close".into();
        other.owner = Some("crate::Other".into());
        assert!(!trait_impl_method(&inherent));
        assert!(duplicate_rule_applies(
            alternative,
            alternative,
            &inherent,
            &other
        ));
    }

    #[test]
    fn combinations_emit_each_mathematical_subset_once() {
        let slots = [
            ("a".into(), "i32".into()),
            ("b".into(), "i32".into()),
            ("c".into(), "i32".into()),
            ("d".into(), "i32".into()),
        ];
        let mut groups = Vec::new();
        let mut remaining = 6;
        combinations(&slots, 2, 0, &mut Vec::new(), &mut groups, &mut remaining).unwrap();
        assert_eq!(groups.len(), 6);
        assert_eq!(groups.into_iter().collect::<BTreeSet<_>>().len(), 6);
        assert_eq!(remaining, 0);

        let mut remaining = 5;
        assert!(
            combinations(
                &slots,
                2,
                0,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut remaining,
            )
            .is_err()
        );
    }

    #[test]
    fn closed_slot_groups_report_one_maximal_group_per_supporting_set() {
        let slot = |name: &str| (name.to_string(), "i32".to_string());
        let wide = vec![slot("a"), slot("b"), slot("c"), slot("d"), slot("e")];
        let narrow = vec![slot("a"), slot("b"), slot("c"), slot("z")];
        let populations = [(0, wide.clone()), (1, wide.clone()), (2, wide), (3, narrow)];
        let mut remaining = 100;
        let groups = closed_slot_groups(&populations, 3, 3, &mut remaining).unwrap();
        assert_eq!(
            groups.into_iter().collect::<Vec<_>>(),
            [
                (
                    vec![slot("a"), slot("b"), slot("c")],
                    BTreeSet::from([0, 1, 2, 3])
                ),
                (
                    vec![slot("a"), slot("b"), slot("c"), slot("d"), slot("e")],
                    BTreeSet::from([0, 1, 2])
                ),
            ]
        );
        assert_eq!(
            remaining,
            100 - 10 - 1,
            "identical declarations enumerate once and the unshared slot z is pruned"
        );
        let mut remaining = 100;
        assert!(
            closed_slot_groups(&populations, 3, 5, &mut remaining)
                .unwrap()
                .is_empty()
        );
        let mut remaining = 10;
        assert_eq!(
            closed_slot_groups(&populations, 3, 3, &mut remaining).unwrap_err(),
            "maximum_group_combinations budget exceeded"
        );
    }

    #[test]
    fn raw_and_optional_types_follow_spelled_rust_syntax() {
        for source in ["i32", "&str", "String", "std::string::String"] {
            let ty: Type = syn::parse_str(source).unwrap();
            assert!(raw(&ty), "raw type: {source}");
        }
        for source in [
            "Vec<i32>",
            "i32<String>",
            "domain::AccountId",
            "<T as Trait>::Item",
        ] {
            let ty: Type = syn::parse_str(source).unwrap();
            assert!(!raw(&ty), "non-raw type: {source}");
        }

        for source in [
            "Option<i32>",
            "std::option::Option<String>",
            "core::option::Option<&str>",
        ] {
            let ty: Type = syn::parse_str(source).unwrap();
            assert!(optional(&ty), "optional type: {source}");
        }
        for source in [
            "Option",
            "Option<i32, i64>",
            "Maybe<i32>",
            "&Option<i32>",
            "<T as Trait>::Option<i32>",
        ] {
            let ty: Type = syn::parse_str(source).unwrap();
            assert!(!optional(&ty), "non-optional type: {source}");
        }
    }

    #[test]
    fn accessor_shape_requires_a_receiver_and_exact_field_transfer() {
        for source in [
            "fn value(&self) -> i32 { self.value }",
            "fn value(&self) -> &i32 { &self.value }",
            "fn set_value(&mut self, value: i32) { self.value = value; }",
        ] {
            assert!(accessor(&method(source)), "accessor: {source}");
        }
        for source in [
            "fn value(&self) -> i32 { self.value + 1 }",
            "fn set_value(&mut self, value: i32) { self.value = other; }",
            "fn set_value(&mut self, value: i32, other: i32) { self.value = value; }",
            "fn set_value(&mut self, value: i32) { self.value = 1; }",
        ] {
            assert!(!accessor(&method(source)), "non-accessor: {source}");
        }
    }

    #[test]
    fn forwarding_shape_requires_receiver_projection_and_parameter_passthrough() {
        for source in [
            "fn send(&self, value: i32) { self.client.send(value) }",
            "fn send(&self, value: i32) { send(&self.client, value) }",
            "fn send(&self, value: i32) { send(self.client, value) }",
        ] {
            assert!(forwarding(&method(source)), "forwarder: {source}");
        }
        for source in [
            "fn send(&self, value: i32) { client.send(value) }",
            "fn send(&self, value: i32) { send(value) }",
            "fn send(&self, value: i32) { send(other, value) }",
            "fn send(&self, value: i32) { (self.callback)(self.client, value) }",
            "fn send(&self, value: i32) { self.client.send(value + 1) }",
            "fn send(&self, value: i32) { self.client.send(1) }",
        ] {
            assert!(!forwarding(&method(source)), "non-forwarder: {source}");
        }
    }

    #[test]
    fn type_pattern_applicability_requires_each_independent_precondition() {
        assert!(forwarding_applicable(true, 1));
        assert!(!forwarding_applicable(false, 1));
        assert!(!forwarding_applicable(true, 0));

        assert!(temporary_fields_applicable(true, false, 1));
        assert!(!temporary_fields_applicable(false, false, 1));
        assert!(!temporary_fields_applicable(true, true, 1));
        assert!(!temporary_fields_applicable(true, false, 0));

        assert_eq!(comment_body_line_total(3, 2), 5);
        assert_eq!(comment_body_line_total(usize::MAX, 1), usize::MAX);
        assert!(comment_share_applicable(true, 1));
        assert!(!comment_share_applicable(false, 1));
        assert!(!comment_share_applicable(true, 0));
    }

    #[test]
    fn normalized_literal_tags_preserve_literal_families_and_numeric_suffixes() {
        for (source, expected) in [
            ("\"text\"", Some("str")),
            ("b\"bytes\"", Some("bytes")),
            ("c\"cstr\"", Some("cstr")),
            ("'x'", Some("char")),
            ("b'x'", Some("byte")),
            ("true", None),
        ] {
            let literal: Lit = syn::parse_str(source).unwrap();
            assert_eq!(simple_literal_tag(&literal), expected, "{source}");
        }
        for (source, expected) in [
            ("42", Some("int:".to_string())),
            ("42_u64", Some("int:u64".to_string())),
            ("1.5", Some("float:".to_string())),
            ("1.5_f32", Some("float:f32".to_string())),
            ("'x'", None),
        ] {
            let literal: Lit = syn::parse_str(source).unwrap();
            assert_eq!(numeric_literal_tag(&literal), expected, "{source}");
        }
        for (source, expected) in [
            ("\"text\"", "str"),
            ("b'x'", "byte"),
            ("42_u64", "int:u64"),
            ("1.5_f32", "float:f32"),
        ] {
            let token = source
                .parse::<TokenStream>()
                .unwrap()
                .into_iter()
                .next()
                .unwrap();
            let TokenTree::Literal(literal) = token else {
                panic!("expected literal token: {source}");
            };
            assert_eq!(literal_tag(&literal), expected, "{source}");
        }
    }

    #[test]
    fn keyword_and_variant_normalization_preserve_domain_owners() {
        for keyword in ["fn", "self", "Self", "yield"] {
            assert!(rust_keyword(keyword));
        }
        for identifier in ["function", "account", "String"] {
            assert!(!rust_keyword(identifier));
        }

        for pattern in [
            syn::parse_quote!(State::Ready),
            syn::parse_quote!(State::Ready { value }),
            syn::parse_quote!(State::Ready(value)),
        ] {
            let mut paths = Vec::new();
            variant_paths(&pattern, &mut paths);
            assert_eq!(paths, [(vec!["State".into()], "Ready".into())]);
        }
        let unqualified: Pat = syn::parse_quote!(Ready);
        let mut paths = Vec::new();
        variant_paths(&unqualified, &mut paths);
        assert!(paths.is_empty());

        let unqualified_path: Path = syn::parse_quote!(Ready);
        push_variant_path(&unqualified_path, &mut paths);
        assert!(paths.is_empty());
    }
}
