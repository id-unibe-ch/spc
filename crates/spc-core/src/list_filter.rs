//! Filter language of `spc <incident|case> list --filter`.
//!
//! A query is a whitespace-separated list of terms combined with AND:
//! `qualifier:value[,value...]` (values OR-combined), `-qualifier:...` to negate, and bare
//! words that become a full-text search. Values may be quoted with `"` to include spaces,
//! commas, or colons; quoted values are never treated as the keywords `me`, `mine`, or `none`.

use anyhow::{Context, bail};

use crate::attention::Attention;
use crate::client::ServiceNowClient;
use crate::images::is_valid_sys_id;
use crate::query::{Atom, Condition, ListQuery, Operator};
use crate::resolution::FieldChoice;
use crate::ticket::TicketKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Qualifier {
    Assignee,
    Group,
    State,
    Priority,
    Number,
    ShortDescription,
    Attention,
}

impl Qualifier {
    fn name(self) -> &'static str {
        match self {
            Self::Assignee => "assignee",
            Self::Group => "group",
            Self::State => "state",
            Self::Priority => "priority",
            Self::Number => "number",
            Self::ShortDescription => "short",
            Self::Attention => "attention",
        }
    }

    fn parse(name: &str) -> anyhow::Result<Self> {
        Ok(match name.to_ascii_lowercase().replace('-', "_").as_str() {
            "assignee" | "assigned_to" => Self::Assignee,
            "group" | "assignment_group" => Self::Group,
            "state" => Self::State,
            "priority" => Self::Priority,
            "number" => Self::Number,
            "short" | "short_description" => Self::ShortDescription,
            "attention" => Self::Attention,
            _ => bail!(
                "unknown filter qualifier {name:?} (expected assignee, group, state, priority, \
                 number, short, or attention)"
            ),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Value {
    pub text: String,
    pub quoted: bool,
}

impl Value {
    fn is_keyword(&self, keyword: &str) -> bool {
        !self.quoted && self.text.eq_ignore_ascii_case(keyword)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Term {
    pub negated: bool,
    pub qualifier: Qualifier,
    pub values: Vec<Value>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Parsed {
    pub terms: Vec<Term>,
    /// Bare words, joined into the full-text search.
    pub words: Vec<String>,
}

/// One character of a token and whether it appeared inside quotes.
type Token = Vec<(char, bool)>;

fn tokenize(input: &str) -> anyhow::Result<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut current: Token = Vec::new();
    let mut started = false;
    let mut quoted = false;
    for ch in input.chars() {
        if ch.is_control() && !ch.is_whitespace() {
            bail!("filter cannot contain control characters");
        }
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
                // Marks an empty quoted value (`""`) so it is not silently dropped.
                if !quoted && current.last().is_none_or(|(_, q)| !q) {
                    current.push(('\0', true));
                }
            }
            ch if ch.is_whitespace() && !quoted => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            ch => {
                current.push((ch, quoted));
                started = true;
            }
        }
    }
    if quoted {
        bail!("filter has an unterminated quote");
    }
    if started {
        tokens.push(current);
    }
    Ok(tokens)
}

fn text(chars: &[(char, bool)]) -> String {
    chars
        .iter()
        .filter(|(ch, _)| *ch != '\0')
        .map(|(ch, _)| ch)
        .collect()
}

/// Parses a filter query; see the module documentation for the syntax.
pub fn parse(input: &str) -> anyhow::Result<Parsed> {
    let mut parsed = Parsed::default();
    for token in tokenize(input)? {
        let colon = token.iter().position(|&(ch, quoted)| ch == ':' && !quoted);
        let Some(colon) = colon.filter(|&colon| token[..colon].iter().all(|(_, q)| !q)) else {
            let word = text(&token);
            if !word.trim().is_empty() {
                parsed.words.push(word);
            }
            continue;
        };
        let name = text(&token[..colon]);
        let (negated, name) = match name.strip_prefix('-') {
            Some(name) => (true, name.to_owned()),
            None => (false, name),
        };
        let qualifier = Qualifier::parse(&name)?;
        let mut values = Vec::new();
        for part in token[colon + 1..].split(|&(ch, quoted)| ch == ',' && !quoted) {
            let value = Value {
                text: text(part).trim().to_owned(),
                quoted: part.iter().any(|(_, quoted)| *quoted),
            };
            if value.text.is_empty() {
                bail!("filter {name}: has an empty value");
            }
            if qualifier == Qualifier::Attention {
                attention_value(&value)?;
            }
            values.push(value);
        }
        parsed.terms.push(Term {
            negated,
            qualifier,
            values,
        });
    }
    Ok(parsed)
}

/// Data fetched from ServiceNow that some terms need.
#[derive(Debug, Default)]
pub struct Lookups {
    pub user_sys_id: Option<String>,
    pub group_ids: Option<Vec<String>>,
    pub states: Option<Vec<FieldChoice>>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Needs {
    pub user: bool,
    pub groups: bool,
    pub states: bool,
}

impl Parsed {
    pub fn needs(&self) -> Needs {
        let mut needs = Needs::default();
        for term in &self.terms {
            for value in &term.values {
                match term.qualifier {
                    Qualifier::Assignee if value.is_keyword("me") => needs.user = true,
                    Qualifier::Group if value.is_keyword("mine") => needs.groups = true,
                    Qualifier::State if value.text.parse::<i64>().is_err() => needs.states = true,
                    _ => {}
                }
            }
        }
        needs.user |= needs.groups;
        needs
    }

    /// Builds the query conditions; `context` must satisfy [`Parsed::needs`].
    pub fn conditions(&self, context: &Lookups) -> anyhow::Result<Vec<Condition>> {
        let mut conditions = Vec::new();
        for term in &self.terms {
            if term.qualifier == Qualifier::Attention {
                conditions.extend(attention_conditions(term)?);
                continue;
            }
            let atoms = term_atoms(term, context)?;
            if term.negated {
                // NOT (a OR b) is (NOT a) AND (NOT b).
                for atom in atoms {
                    conditions.push(Condition {
                        any_of: vec![negate(atom, term.qualifier)?],
                    });
                }
            } else {
                conditions.push(Condition { any_of: atoms });
            }
        }
        Ok(conditions)
    }
}

fn negate(atom: Atom, qualifier: Qualifier) -> anyhow::Result<Atom> {
    let operator = match atom.operator {
        Operator::Equals => Operator::NotEquals,
        Operator::Like => Operator::NotLike,
        Operator::In => Operator::NotIn,
        Operator::IsEmpty => Operator::IsNotEmpty,
        _ => bail!("{} filters cannot be negated", qualifier.name()),
    };
    Ok(Atom { operator, ..atom })
}

fn term_atoms(term: &Term, context: &Lookups) -> anyhow::Result<Vec<Atom>> {
    let mut atoms = Vec::new();
    match term.qualifier {
        Qualifier::Assignee => {
            for value in &term.values {
                if value.is_keyword("none") {
                    atoms.push(Atom::new("assigned_to", Operator::IsEmpty, Vec::new()));
                } else if value.is_keyword("me") {
                    let id = context
                        .user_sys_id
                        .clone()
                        .context("current user is unknown")?;
                    atoms.push(Atom::new("assigned_to", Operator::Equals, vec![id]));
                } else {
                    let text = vec![value.text.clone()];
                    atoms.push(Atom::new("assigned_to.name", Operator::Like, text.clone()));
                    atoms.push(Atom::new("assigned_to.user_name", Operator::Like, text));
                }
            }
        }
        Qualifier::Group => {
            for value in &term.values {
                if value.is_keyword("none") {
                    atoms.push(Atom::new("assignment_group", Operator::IsEmpty, Vec::new()));
                } else if value.is_keyword("mine") {
                    let ids = context
                        .group_ids
                        .clone()
                        .context("your groups are unknown")?;
                    if ids.is_empty() {
                        bail!("you are not a member of any group");
                    }
                    atoms.push(Atom::new("assignment_group", Operator::In, ids));
                } else {
                    atoms.push(Atom::new(
                        "assignment_group.name",
                        Operator::Like,
                        vec![value.text.clone()],
                    ));
                }
            }
        }
        Qualifier::State => {
            let codes = term
                .values
                .iter()
                .map(|value| state_code(value, context.states.as_deref()))
                .collect::<anyhow::Result<Vec<_>>>()?;
            atoms.push(Atom::new("state", Operator::In, codes));
        }
        Qualifier::Priority => {
            let codes = term
                .values
                .iter()
                .map(|value| match value.text.parse::<u8>() {
                    Ok(code @ 1..=5) => Ok(code.to_string()),
                    _ => bail!("priority must be 1-5, got {:?}", value.text),
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            atoms.push(Atom::new("priority", Operator::In, codes));
        }
        Qualifier::Number => {
            for value in &term.values {
                atoms.push(Atom::new(
                    "number",
                    Operator::StartsWith,
                    vec![value.text.clone()],
                ));
            }
        }
        Qualifier::ShortDescription => {
            for value in &term.values {
                atoms.push(Atom::new(
                    "short_description",
                    Operator::Like,
                    vec![value.text.clone()],
                ));
            }
        }
        Qualifier::Attention => bail!("attention filters are not single conditions"),
    }
    Ok(atoms)
}

/// Attentions are AND-combined conditions themselves: alternatives are distributed into one
/// clause per combination (dropping clauses that always hold or are implied by others),
/// negations are concatenated.
fn attention_conditions(term: &Term) -> anyhow::Result<Vec<Condition>> {
    let mut combined: Option<Vec<Condition>> = None;
    for value in &term.values {
        let attention = attention_value(value)?;
        let conditions = if term.negated {
            attention.negated_conditions()
        } else {
            attention.conditions()
        }
        .context("attention filter is local only")?;
        combined = Some(match combined {
            None => conditions,
            Some(previous) if term.negated => [previous, conditions].concat(),
            Some(previous) => previous
                .iter()
                .flat_map(|left| {
                    conditions.iter().map(move |right| {
                        let mut any_of = left.any_of.clone();
                        for atom in &right.any_of {
                            if !any_of.contains(atom) {
                                any_of.push(atom.clone());
                            }
                        }
                        Condition { any_of }
                    })
                })
                .filter(|condition| !always_holds(condition))
                .collect(),
        });
    }
    Ok(absorb(combined.unwrap_or_default()))
}

/// Drops clauses implied by another one (a superset of its atoms), keeping the first of equals.
fn absorb(conditions: Vec<Condition>) -> Vec<Condition> {
    let within = |small: &Condition, large: &Condition| {
        small.any_of.iter().all(|atom| large.any_of.contains(atom))
    };
    conditions
        .iter()
        .enumerate()
        .filter(|(index, condition)| {
            !conditions.iter().enumerate().any(|(other_index, other)| {
                other_index != *index
                    && within(other, condition)
                    && (!within(condition, other) || other_index < *index)
            })
        })
        .map(|(_, condition)| condition.clone())
        .collect()
}

/// Whether an OR clause contains a comparison and its complement.
fn always_holds(condition: &Condition) -> bool {
    condition.any_of.iter().any(|atom| {
        let complement = match atom.operator {
            Operator::In => Operator::NotIn,
            Operator::Equals => Operator::NotEquals,
            _ => return false,
        };
        condition.any_of.iter().any(|other| {
            other.field == atom.field && other.operator == complement && other.values == atom.values
        })
    })
}

/// `reply`, `resolved-reply`, and `new` are server-side fields; `updated` depends on what this machine has seen,
/// so filtering on it would break paging and is rejected.
fn attention_value(value: &Value) -> anyhow::Result<Attention> {
    match value.text.to_ascii_lowercase().as_str() {
        "reply" => Ok(Attention::Reply),
        "resolved-reply" => Ok(Attention::ResolvedReply),
        "new" => Ok(Attention::New),
        "updated" => bail!(
            "attention:updated cannot be filtered on the server (it is tracked locally); \
             updated tickets are marked in the list instead"
        ),
        _ => bail!(
            "unknown attention {:?} (expected reply, resolved-reply, or new)",
            value.text
        ),
    }
}

fn state_code(value: &Value, states: Option<&[FieldChoice]>) -> anyhow::Result<String> {
    if value.text.parse::<i64>().is_ok() {
        return Ok(value.text.clone());
    }
    let states = states.context("states are unknown")?;
    let wanted = normalize_label(&value.text);
    states
        .iter()
        .find(|choice| {
            normalize_label(choice.label()) == wanted || normalize_label(&choice.value) == wanted
        })
        .map(|choice| choice.value.clone())
        .with_context(|| {
            let labels: Vec<&str> = states.iter().map(FieldChoice::label).collect();
            format!(
                "unknown state {:?} (expected one of: {})",
                value.text,
                labels.join(", ")
            )
        })
}

fn normalize_label(label: &str) -> String {
    label
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// CLI options that shape a ticket list.
#[derive(Debug, Default)]
pub struct ListOptions {
    pub filters: Vec<String>,
    pub search: Option<String>,
    pub assigned_to_me: bool,
    pub assigned_to_group: bool,
    pub include_inactive: bool,
    pub sort: crate::query::Sort,
}

impl ListOptions {
    /// Parses all filters, including the shortcut flags, into one query.
    pub fn parse(&self) -> anyhow::Result<Parsed> {
        let mut parsed = Parsed::default();
        for filter in &self.filters {
            let more = parse(filter)?;
            parsed.terms.extend(more.terms);
            parsed.words.extend(more.words);
        }
        let keyword = |text: &str| Value {
            text: text.to_owned(),
            quoted: false,
        };
        if self.assigned_to_me {
            parsed.terms.push(Term {
                negated: false,
                qualifier: Qualifier::Assignee,
                values: vec![keyword("me")],
            });
        }
        if self.assigned_to_group {
            parsed.terms.push(Term {
                negated: false,
                qualifier: Qualifier::Group,
                values: vec![keyword("mine")],
            });
        }
        if let Some(search) = self.search.as_deref().filter(|s| !s.trim().is_empty()) {
            parsed.words.insert(0, search.trim().to_owned());
        }
        Ok(parsed)
    }

    /// Builds the list query, fetching the current user, groups, or states only when needed.
    pub async fn query(
        &self,
        client: &ServiceNowClient,
        kind: TicketKind,
    ) -> anyhow::Result<ListQuery> {
        self.query_impl(client, Some(kind), None).await
    }

    pub async fn query_for_table(
        &self,
        client: &ServiceNowClient,
        table: &str,
    ) -> anyhow::Result<ListQuery> {
        self.query_impl(client, None, Some(table)).await
    }

    async fn query_impl(
        &self,
        client: &ServiceNowClient,
        kind: Option<TicketKind>,
        table: Option<&str>,
    ) -> anyhow::Result<ListQuery> {
        let parsed = self.parse()?;
        if table.is_some()
            && parsed
                .terms
                .iter()
                .any(|term| term.qualifier == Qualifier::Attention)
        {
            bail!("this table does not support attention filtering");
        }
        if kind == Some(TicketKind::Outage)
            && (parsed.terms.iter().any(|term| {
                matches!(
                    term.qualifier,
                    Qualifier::Assignee
                        | Qualifier::Group
                        | Qualifier::State
                        | Qualifier::Priority
                        | Qualifier::Attention
                )
            }) || !matches!(
                self.sort.column,
                crate::query::Column::Number | crate::query::Column::ShortDescription
            ))
        {
            bail!("outage lists support number and short-description filters and sorting only");
        }
        let needs = parsed.needs();
        let mut context = Lookups::default();
        if needs.user {
            let user = client.current_user().await?;
            let id = user
                .user_sys_id
                .filter(|id| is_valid_sys_id(id))
                .context("ServiceNow did not return a valid sys_id for the current user")?;
            if needs.groups {
                context.group_ids = Some(client.user_group_ids(&id).await?);
            }
            context.user_sys_id = Some(id);
        }
        if needs.states {
            context.states = Some(if let Some(table) = table {
                client
                    .table_state_choices(table)
                    .await
                    .context("could not load table states")?
            } else {
                client
                    .state_choices(kind.expect("ticket query has a kind"))
                    .await
                    .context("could not load the ticket states")?
            });
        }
        Ok(ListQuery {
            active_only: !self.include_inactive,
            conditions: parsed.conditions(&context)?,
            search: (!parsed.words.is_empty()).then(|| parsed.words.join(" ")),
            sort: self.sort,
            ..ListQuery::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use mockito::{Matcher, Server};

    use super::*;
    use crate::credentials::LoginProfile;

    fn encode(input: &str, lookups: &Lookups) -> anyhow::Result<String> {
        let query = ListQuery {
            conditions: parse(input)?.conditions(lookups)?,
            ..ListQuery::default()
        };
        query.encode()
    }

    fn states() -> Vec<FieldChoice> {
        [("1", "New"), ("2", "In Progress"), ("3", "On Hold")]
            .into_iter()
            .map(|(value, label)| FieldChoice {
                value: value.into(),
                label: label.into(),
            })
            .collect()
    }

    #[test]
    fn parses_qualifiers_quotes_negation_and_words() {
        let parsed =
            parse(r#"vpn  Assignee:"Doe, Jane",me -state:"in progress" "two words""#).unwrap();
        assert_eq!(parsed.words, ["vpn", "two words"]);
        assert_eq!(parsed.terms.len(), 2);
        assert_eq!(parsed.terms[0].qualifier, Qualifier::Assignee);
        assert_eq!(
            parsed.terms[0].values,
            [
                Value {
                    text: "Doe, Jane".into(),
                    quoted: true
                },
                Value {
                    text: "me".into(),
                    quoted: false
                }
            ]
        );
        assert!(parsed.terms[1].negated);
        assert_eq!(parsed.terms[1].values[0].text, "in progress");
        assert_eq!(
            parsed.needs(),
            Needs {
                user: true,
                groups: false,
                states: true
            }
        );
    }

    #[test]
    fn rejects_malformed_filters() {
        for input in [
            "assignee:",
            "assignee:a,,b",
            r#"assignee:"""#,
            "owner:x",
            r#"state:"new"#,
            "short:a\u{7}b",
        ] {
            assert!(parse(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn encodes_every_qualifier() {
        let lookups = Lookups {
            user_sys_id: Some("u1".into()),
            group_ids: Some(vec!["g1".into(), "g2".into()]),
            states: Some(states()),
        };
        assert_eq!(
            encode(
                r#"assignee:me,ada,none group:mine,"Service Desk" state:new,in-progress,6 priority:1,2 number:INC04 short:vpn"#,
                &lookups
            )
            .unwrap(),
            "assigned_to=u1^ORassigned_to.nameLIKEada^ORassigned_to.user_nameLIKEada\
             ^ORassigned_toISEMPTY^assignment_groupINg1,g2^ORassignment_group.nameLIKEService Desk\
             ^stateIN1,2,6^priorityIN1,2^numberSTARTSWITHINC04^short_descriptionLIKEvpn\
             ^ORDERBYDESCnumber"
        );
    }

    #[test]
    fn negation_excludes_every_alternative() {
        let lookups = Lookups::default();
        assert_eq!(
            encode("-assignee:none,ada -priority:4,5", &lookups).unwrap(),
            "assigned_toISNOTEMPTY^assigned_to.nameNOT LIKEada^assigned_to.user_nameNOT LIKEada\
             ^priorityNOT IN4,5^ORDERBYDESCnumber"
        );
        assert!(encode("-number:INC", &lookups).is_err());
    }

    #[test]
    fn attention_uses_server_fields_and_rejects_local_updated() {
        let lookups = Lookups::default();
        let caller = "ref_incident.caller_id";
        let affected = "ref_sn_customerservice_unibe_case.u_affected_user";
        let me = "javascript:gs.getUserID()";
        let not_mine =
            format!("{caller}!={me}^OR{caller}ISEMPTY^{affected}!={me}^OR{affected}ISEMPTY");
        assert_eq!(
            encode("attention:reply,NEW", &lookups).unwrap(),
            format!(
                "u_customer_reply_pending=true^ORstateIN1,-5,101^stateNOT IN6,20\
                 ^ORstateIN1,-5,101^{caller}!={me}^OR{caller}ISEMPTY\
                 ^ORstateIN1,-5,101^{affected}!={me}^OR{affected}ISEMPTY\
                 ^ORstateIN1,-5,101^ORDERBYDESCnumber"
            )
        );
        // Both reply kinds together no longer depend on the state.
        assert_eq!(
            encode("attention:reply,resolved-reply", &lookups).unwrap(),
            format!("u_customer_reply_pending=true^{not_mine}^ORDERBYDESCnumber")
        );
        assert_eq!(
            encode("-attention:reply", &lookups).unwrap(),
            format!(
                "u_customer_reply_pending!=true^ORstateIN6,20^OR{caller}={me}^OR{affected}={me}\
                 ^ORDERBYDESCnumber"
            )
        );
        assert_eq!(
            encode("-attention:resolved-reply,new", &lookups).unwrap(),
            format!(
                "u_customer_reply_pending!=true^ORstateNOT IN6,20^OR{caller}={me}^OR{affected}={me}\
                 ^stateNOT IN1,-5,101^ORDERBYDESCnumber"
            )
        );
        let error = parse("attention:updated").unwrap_err().to_string();
        assert!(error.contains("tracked locally"), "{error}");
        assert!(parse("attention:soon").is_err());
    }

    #[test]
    fn quoted_keywords_are_names_and_unknown_values_fail() {
        let lookups = Lookups {
            states: Some(states()),
            group_ids: Some(Vec::new()),
            ..Lookups::default()
        };
        assert_eq!(
            encode(r#"assignee:"me""#, &lookups).unwrap(),
            "assigned_to.nameLIKEme^ORassigned_to.user_nameLIKEme^ORDERBYDESCnumber"
        );
        for input in ["state:closed", "priority:0", "group:mine", "assignee:a^ORb"] {
            assert!(encode(input, &lookups).is_err(), "{input:?}");
        }
    }

    #[test]
    fn options_merge_flags_search_and_words() {
        let options = ListOptions {
            filters: vec!["printer".into(), "state:1".into()],
            search: Some(" vpn ".into()),
            assigned_to_me: true,
            assigned_to_group: true,
            ..ListOptions::default()
        };
        let parsed = options.parse().unwrap();
        assert_eq!(parsed.words, ["vpn", "printer"]);
        let qualifiers: Vec<_> = parsed.terms.iter().map(|term| term.qualifier).collect();
        assert_eq!(
            qualifiers,
            [Qualifier::State, Qualifier::Assignee, Qualifier::Group]
        );
    }

    #[tokio::test]
    async fn query_looks_up_user_and_groups_only_when_needed() {
        let mut server = Server::new_async().await;
        let user = server
            .mock("GET", "/api/now/ui/user/current_user")
            .with_body(r#"{"result":{"user_name":"jdoe","user_sys_id":"u1"}}"#)
            .expect(1)
            .create_async()
            .await;
        let groups = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "user=u1".into(),
            ))
            .with_body(r#"{"result":[{"group":{"value":"g1"}}]}"#)
            .expect(1)
            .create_async()
            .await;
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        let client = ServiceNowClient::new(&profile).unwrap();

        let options = ListOptions {
            filters: vec!["printer".into()],
            assigned_to_me: true,
            assigned_to_group: true,
            include_inactive: true,
            sort: crate::query::Sort {
                column: crate::query::Column::Priority,
                descending: false,
            },
            ..ListOptions::default()
        };
        let query = options.query(&client, TicketKind::Incident).await.unwrap();
        assert_eq!(
            query.encode().unwrap(),
            "assigned_to=u1^assignment_groupINg1^123TEXTQUERY321=printer^ORDERBYpriority"
        );

        let plain = ListOptions::default()
            .query(&client, TicketKind::Incident)
            .await
            .unwrap();
        assert_eq!(plain.encode().unwrap(), "active=true^ORDERBYDESCnumber");
        user.assert_async().await;
        groups.assert_async().await;
    }

    #[tokio::test]
    async fn generic_state_filter_uses_its_own_table_choices() {
        let mut server = Server::new_async().await;
        let metadata = server.mock("GET", "/api/now/ui/meta/sysapproval_approver")
            .with_body(r#"{"result":{"columns":{"state":{"filterable":true,"choices":[{"value":"not_requested","label":"Not Yet Requested"},{"value":"requested","label":"Requested"}]}}}}"#)
            .expect(2)
            .create_async().await;
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        let client = ServiceNowClient::new(&profile).unwrap();
        for value in ["\"Not Yet Requested\"", "not_requested"] {
            let options = ListOptions {
                filters: vec![format!("state:{value}")],
                include_inactive: true,
                ..ListOptions::default()
            };
            assert_eq!(
                options
                    .query_for_table(&client, "sysapproval_approver")
                    .await
                    .unwrap()
                    .encode()
                    .unwrap(),
                "stateINnot_requested^ORDERBYDESCnumber"
            );
        }
        metadata.assert_async().await;
    }
}
