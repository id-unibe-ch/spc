use anyhow::{Context, bail};
use serde_json::Value;

use crate::query::{Column, ListQuery, Sort};
use crate::ticket::{ListedTicket, TicketKind, TicketSummary, normalize_record_for_kind};

#[derive(Clone, Debug)]
pub struct SavedList {
    pub sys_id: String,
    pub title: String,
    pub table: String,
    pub condition: String,
    pub fixed_query: String,
}

#[derive(Clone, Debug)]
pub struct Source {
    pub label: String,
    pub kind: SourceKind,
    pub saved: Option<SavedList>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceKind {
    Single(TicketKind),
    Mixed,
    Queue,
    Unsupported,
}

impl Source {
    pub fn queue() -> Self {
        Self {
            label: "Queue".to_owned(),
            kind: SourceKind::Queue,
            saved: None,
        }
    }

    pub fn default(kind: TicketKind) -> Self {
        Self {
            label: kind.plural().to_owned(),
            kind: SourceKind::Single(kind),
            saved: None,
        }
    }

    pub fn from_saved(saved: SavedList) -> Self {
        let kind = match saved.table.as_str() {
            "task" => SourceKind::Mixed,
            table => {
                TicketKind::from_table(table).map_or(SourceKind::Unsupported, SourceKind::Single)
            }
        };
        let label = if kind == SourceKind::Unsupported {
            format!("{} ({})", saved.title.trim(), saved.table)
        } else {
            saved.title.trim().to_owned()
        };
        Self {
            label,
            kind,
            saved: Some(saved),
        }
    }
}

fn field<'a>(row: &'a Value, name: &str) -> anyhow::Result<&'a str> {
    row.get(name)
        .and_then(|value| value.get("value").unwrap_or(value).as_str())
        .with_context(|| format!("My lists entry has no {name}"))
}

pub fn parse(body: &[u8]) -> anyhow::Result<Vec<SavedList>> {
    let response: Value = serde_json::from_slice(body).context("invalid My lists response")?;
    let rows = response["result"]
        .as_array()
        .context("My lists response has no result array")?;
    rows.iter()
        .map(|row| {
            if row.get("active").is_some() {
                match field(row, "active")? {
                    "true" => {}
                    "false" => return Ok(None),
                    _ => bail!("My lists entry has invalid active value"),
                }
            }
            let id = field(row, "sys_id")?;
            if !crate::images::is_valid_sys_id(id) {
                bail!("My lists entry has invalid sys_id");
            }
            Ok(Some(SavedList {
                sys_id: id.to_owned(),
                title: field(row, "title")?.trim().to_owned(),
                table: field(row, "table")?.to_owned(),
                condition: field(row, "condition")?.to_owned(),
                fixed_query: field(row, "fixed_query").unwrap_or("").to_owned(),
            }))
        })
        .collect::<anyhow::Result<Vec<_>>>()
        .map(|entries| entries.into_iter().flatten().collect())
}

pub fn sort_by_title(lists: &mut [SavedList]) {
    lists.sort_by_cached_key(|list| {
        (
            list.title.trim().to_lowercase(),
            list.title.trim().to_owned(),
            list.table.clone(),
            list.condition.clone(),
            list.fixed_query.clone(),
            list.sys_id.clone(),
        )
    });
}

fn split_branches(expression: &str, ordering: &mut Vec<String>) -> anyhow::Result<Vec<String>> {
    if expression.contains("^^") {
        bail!("saved list contains escaped carets that cannot be safely refined");
    }
    let mut branches = vec![String::new()];
    let mut ended = false;
    for term in expression.split('^').filter(|term| !term.is_empty()) {
        if term == "EQ" {
            ended = true;
        } else if term.starts_with("ORDERBY") {
            ordering.push(term.to_owned());
        } else if term.starts_with("GROUPBY") {
            continue;
        } else {
            if ended {
                bail!("saved list contains conditions after its query terminator");
            }
            if term.starts_with("RLQUERY")
                || term.starts_with("ENDRLQUERY")
                || term.starts_with("JOIN")
            {
                bail!("saved list contains a query directive that cannot be safely refined");
            }
            if let Some(term) = term.strip_prefix("NQ") {
                if term.is_empty() || branches.last().is_some_and(String::is_empty) {
                    bail!("saved list contains an invalid NQ condition");
                }
                branches.push(term.to_owned());
            } else {
                let branch = branches.last_mut().expect("at least one branch");
                if term.starts_with("OR") && branch.is_empty() {
                    bail!("saved list starts with an OR condition");
                }
                if !branch.is_empty() {
                    branch.push('^');
                }
                branch.push_str(term);
            }
        }
    }
    Ok(branches)
}

impl SavedList {
    pub fn grouped(&self) -> bool {
        [&self.fixed_query, &self.condition]
            .into_iter()
            .flat_map(|expression| expression.split('^'))
            .any(|term| term.starts_with("GROUPBY"))
    }

    pub fn initial_sort(&self) -> Option<Sort> {
        let term = self
            .condition
            .split('^')
            .find(|term| term.starts_with("ORDERBY"))?;
        let (descending, field) = if let Some(field) = term.strip_prefix("ORDERBYDESC") {
            (true, field)
        } else {
            (false, term.strip_prefix("ORDERBY")?)
        };
        Column::ALL
            .into_iter()
            .find(|column| column.field() == field)
            .map(|column| Sort { column, descending })
    }

    pub fn has_custom_sort(&self) -> bool {
        [&self.fixed_query, &self.condition]
            .into_iter()
            .flat_map(|expression| expression.split('^'))
            .any(|term| term.starts_with("ORDERBY"))
            && self.initial_sort().is_none()
    }

    pub fn encode(
        &self,
        kind: Option<TicketKind>,
        local: &ListQuery,
        override_sort: bool,
    ) -> anyhow::Result<String> {
        if self.table != "task" && kind.is_none_or(|kind| self.table != kind.table()) {
            bail!("saved list does not match selected ticket type");
        }
        if self.table == "task" && kind.is_some_and(|kind| !TicketKind::TASK_KINDS.contains(&kind))
        {
            bail!("selected ticket type is not available in the shared task table");
        }
        if self.table == "task" && kind.is_none() && local.filters.contains_key(&Column::State) {
            bail!("choose a ticket type before filtering by State");
        }
        let mut ordering = Vec::new();
        let fixed = split_branches(&self.fixed_query, &mut ordering)?;
        let conditions = split_branches(&self.condition, &mut ordering)?;
        if fixed.len().saturating_mul(conditions.len()) > 256 {
            bail!("saved list has too many query branches to safely refine");
        }
        let mut branches = Vec::new();
        for fixed_branch in &fixed {
            for condition in &conditions {
                branches.push(
                    [fixed_branch.as_str(), condition.as_str()]
                        .into_iter()
                        .filter(|term| !term.is_empty())
                        .collect::<Vec<_>>()
                        .join("^"),
                );
            }
        }
        let mut refinements = Vec::new();
        if self.table == "task" {
            refinements.push(match kind {
                Some(kind) => format!("sys_class_name={}", kind.table()),
                None => format!(
                    "sys_class_nameIN{}",
                    TicketKind::TASK_KINDS.map(TicketKind::table).join(",")
                ),
            });
        }

        let encoded = match kind {
            Some(kind) => local.encode_for(kind)?,
            None => local.encode()?,
        };
        let (local_terms, local_sort) = encoded.rsplit_once("^ORDERBY").map_or_else(
            || {
                (
                    "",
                    encoded.strip_prefix("ORDERBY").unwrap_or(encoded.as_str()),
                )
            },
            |(terms, sort)| (terms, sort),
        );
        if !local_terms.is_empty() {
            // `^OR` binds only to the term before it and local terms never start with one, so
            // `saved^a^ORb` is `saved AND (a OR b)`; new queries (`NQ`) would escape the list.
            if local_terms.split('^').any(|term| term.starts_with("NQ")) {
                bail!("this filter cannot safely refine the saved list");
            }
            refinements.push(local_terms.to_owned());
        }
        let refinements = refinements.join("^");
        for branch in &mut branches {
            if !refinements.is_empty() {
                if !branch.is_empty() {
                    branch.push('^');
                }
                branch.push_str(&refinements);
            }
        }
        let mut terms = vec![branches.join("^NQ")];
        if !override_sort && !ordering.is_empty() {
            terms.extend(ordering);
        } else {
            terms.push(format!("ORDERBY{local_sort}"));
        }
        Ok(terms
            .into_iter()
            .filter(|term| !term.is_empty())
            .collect::<Vec<_>>()
            .join("^"))
    }
}

pub fn parse_task_rows(body: &[u8]) -> anyhow::Result<Vec<ListedTicket>> {
    let response: Value = serde_json::from_slice(body).context("invalid task list response")?;
    let rows = response["result"]
        .as_array()
        .context("task list has no result array")?;
    rows.iter()
        .map(|row| {
            let Some(kind) = TicketKind::from_table(field(row, "sys_class_name")?)
                .filter(|kind| TicketKind::TASK_KINDS.contains(kind))
            else {
                bail!("task list contains an unsupported ticket class");
            };
            let mut record = row.clone();
            normalize_record_for_kind(&mut record, kind);
            let summary: TicketSummary =
                serde_json::from_value(record).context("invalid task list row")?;
            Ok(ListedTicket::from_summary(kind, summary))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::Attention;
    use crate::query::{Filter, TextFilter};

    #[test]
    fn unifies_task_list_and_preserves_dynamic_criteria() {
        let saved = SavedList {
            sys_id: String::new(),
            title: "Assigned".into(),
            table: "task".into(),
            condition: "active=true^assigned_toDYNAMICabc^GROUPBYsys_class_name".into(),
            fixed_query: String::new(),
        };
        let entry = Source::from_saved(saved.clone());
        assert_eq!(entry.kind, SourceKind::Mixed);
        assert!(saved.grouped());
        let query = saved.encode(None, &ListQuery::default(), false).unwrap();
        assert_eq!(
            query,
            "active=true^assigned_toDYNAMICabc^sys_class_nameINincident,sn_customerservice_unibe_case,incident_task,change_request,change_task,problem^ORDERBYDESCnumber"
        );
    }

    #[test]
    fn preserves_or_and_refines_each_nq_branch() {
        let saved = SavedList {
            sys_id: String::new(),
            title: "Mixed".into(),
            table: "task".into(),
            condition: "active=true^ORstate=2^NQpriority=1^EQ".into(),
            fixed_query: "assigned_to=me^NQassignment_group=group".into(),
        };
        let query = ListQuery {
            search: Some("printer".into()),
            ..ListQuery::default()
        };
        let encoded = saved
            .encode(Some(TicketKind::Incident), &query, false)
            .unwrap();
        assert_eq!(
            encoded,
            "assigned_to=me^active=true^ORstate=2^sys_class_name=incident^123TEXTQUERY321=printer\
             ^NQassigned_to=me^priority=1^sys_class_name=incident^123TEXTQUERY321=printer\
             ^NQassignment_group=group^active=true^ORstate=2^sys_class_name=incident^123TEXTQUERY321=printer\
             ^NQassignment_group=group^priority=1^sys_class_name=incident^123TEXTQUERY321=printer^ORDERBYDESCnumber"
        );
        let mut unsafe_saved = saved;
        unsafe_saved.condition = "short_descriptionLIKEa^^b".into();
        assert!(unsafe_saved.encode(None, &query, false).is_err());
        unsafe_saved.condition = "RLQUERYtask_ci.task,>=1^ci_item=abc^ENDRLQUERY".into();
        assert!(unsafe_saved.encode(None, &query, false).is_err());
    }

    #[test]
    fn sorts_saved_lists_case_insensitively() {
        let list = |title: &str| SavedList {
            sys_id: String::new(),
            title: title.into(),
            table: "incident".into(),
            condition: String::new(),
            fixed_query: String::new(),
        };
        let mut lists = vec![list("zebra"), list("beta"), list(" Alpha "), list("Beta")];
        sort_by_title(&mut lists);
        assert_eq!(
            lists
                .iter()
                .map(|list| list.title.as_str())
                .collect::<Vec<_>>(),
            [" Alpha ", "Beta", "beta", "zebra"]
        );
    }

    #[test]
    fn parses_my_lists_and_disables_other_tables() {
        let body = br#"{"result":[{"sys_id":{"value":"0123456789abcdef0123456789abcdef"},"title":{"value":"  Cases  "},"table":{"value":"sn_customerservice_unibe_case"},"condition":{"value":"state=2"},"fixed_query":{"value":"active=true"},"active":{"value":"true"}},{"sys_id":{"value":"0123456789abcdef0123456789abcdef"},"title":{"value":"Requests"},"table":{"value":"sc_req_item"},"condition":{"value":""},"active":{"value":"true"}},{"sys_id":{"value":"0123456789abcdef0123456789abcdef"},"title":{"value":"Old"},"table":{"value":"incident"},"condition":{"value":""},"active":{"value":"false"}}]}"#;
        let saved = parse(body).unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(
            Source::from_saved(saved[0].clone()).kind,
            SourceKind::Single(TicketKind::UniBeCase)
        );
        assert_eq!(saved[0].title, "Cases");
        assert_eq!(
            Source::from_saved(saved[1].clone()).kind,
            SourceKind::Unsupported
        );
        assert_eq!(
            saved[0]
                .encode(Some(TicketKind::UniBeCase), &ListQuery::default(), false)
                .unwrap(),
            "active=true^state=2^ORDERBYDESCnumber"
        );
        assert!(parse(br#"{"result":[{"title":"broken"}]}"#).is_err());
    }

    #[test]
    fn outage_saved_lists_are_single_table_sources_not_task_subtypes() {
        let saved = SavedList {
            sys_id: String::new(),
            title: "Outages".into(),
            table: TicketKind::Outage.table().into(),
            condition: String::new(),
            fixed_query: String::new(),
        };
        assert_eq!(
            Source::from_saved(saved.clone()).kind,
            SourceKind::Single(TicketKind::Outage)
        );
        assert_eq!(
            saved
                .encode(Some(TicketKind::Outage), &ListQuery::active(), false)
                .unwrap(),
            "end>=javascript:gs.nowDateTime()^ORendISEMPTY^ORDERBYDESCnumber"
        );
        assert!(!TicketKind::TASK_KINDS.contains(&TicketKind::Outage));
    }

    #[test]
    fn restricts_task_sources_and_refines_without_replacing_saved_sort() {
        let saved = SavedList {
            sys_id: String::new(),
            title: "Incidents".into(),
            table: "task".into(),
            condition: "sys_class_nameINincident,u_id_task^assigned_toDYNAMICabc^ORDERBYpriority"
                .into(),
            fixed_query: "active=true".into(),
        };
        assert_eq!(Source::from_saved(saved.clone()).kind, SourceKind::Mixed);
        let mut query = ListQuery::default();
        query.set_filter(
            Column::ShortDescription,
            Filter::Text(TextFilter {
                value: "printer".into(),
                ..TextFilter::default()
            }),
        );
        assert_eq!(
            saved.encode(None, &query, false).unwrap(),
            "active=true^sys_class_nameINincident,u_id_task^assigned_toDYNAMICabc^sys_class_nameINincident,sn_customerservice_unibe_case,incident_task,change_request,change_task,problem^short_descriptionLIKEprinter^ORDERBYpriority"
        );
        query.ticket_type = Some(TicketKind::Incident);
        assert!(
            saved
                .encode(query.ticket_type, &query, false)
                .unwrap()
                .contains("^sys_class_name=incident^")
        );
        assert!(
            saved
                .encode(query.ticket_type, &query, true)
                .unwrap()
                .ends_with("^ORDERBYDESCnumber")
        );
        query.set_filter(
            Column::State,
            Filter::Text(TextFilter {
                value: "1".into(),
                ..TextFilter::default()
            }),
        );
        query.ticket_type = None;
        assert!(saved.encode(None, &query, false).is_err());

        // Attention clauses contain `^OR` alternatives, which bind to their own condition.
        let replies = ListQuery {
            attention: Some(Attention::Reply),
            ..ListQuery::default()
        };
        let encoded = saved.encode(None, &replies, false).unwrap();
        assert!(
            encoded.contains(
                ",problem^u_customer_reply_pending=true^stateNOT IN6,20\
                 ^ref_incident.caller_id!=javascript:gs.getUserID()^ORref_incident.caller_idISEMPTY^"
            ),
            "{encoded}"
        );
    }

    #[test]
    fn task_rows_keep_raw_class_and_displayed_fields() {
        let body = br#"{"result":[{"sys_class_name":{"value":"incident","display_value":"Vorfall"},"ref_incident.caller_id":{"value":"0123456789abcdef0123456789abcdef","display_value":"Ann","link":"https://x.invalid/u"},"number":{"value":"INC0001","display_value":"INC0001"},"short_description":{"value":"Printer","display_value":"Printer"},"state":{"value":"1","display_value":"New"},"assignment_group":{"value":"group-id","display_value":"Desk"}},{"sys_class_name":{"value":"sn_customerservice_unibe_case","display_value":"UniBe Case"},"ref_sn_customerservice_unibe_case.u_affected_user_email":{"value":"bo@example.org","display_value":"bo@example.org"},"number":{"value":"UniBe0001","display_value":"UniBe0001"},"short_description":{"value":"Case","display_value":"Case"},"priority":{"value":"2","display_value":"2 - High"}}]}"#;
        let rows = parse_task_rows(body).unwrap();
        assert_eq!(rows[0].kind, TicketKind::Incident);
        assert_eq!(rows[0].summary.state, "New");
        assert_eq!(
            rows[0]
                .summary
                .assignment_group
                .as_ref()
                .unwrap()
                .display_value,
            "Desk"
        );
        assert_eq!(
            rows[0].summary.tracking.customer_sys_id,
            "0123456789abcdef0123456789abcdef"
        );
        assert_eq!(rows[1].kind, TicketKind::UniBeCase);
        assert_eq!(rows[1].summary.priority, "2 - High");
        assert!(rows[1].summary.tracking.customer_sys_id.is_empty());
        assert_eq!(
            rows[0].summary.caller_id.as_ref().unwrap().display_value,
            "Ann"
        );
        assert_eq!(rows[1].summary.u_affected_user_email, "bo@example.org");
        let bad = br#"{"result":[{"sys_class_name":{"value":"u_id_task"},"number":{"value":"OTHER1","display_value":"OTHER1"}}]}"#;
        assert!(parse_task_rows(bad).is_err());
        assert!(parse_task_rows(br#"{"result":[{"number":"INC1"}]}"#).is_err());
    }

    #[test]
    fn queue_is_a_distinct_builtin_source() {
        let queue = Source::queue();
        assert_eq!(queue.label, "Queue");
        assert_eq!(queue.kind, SourceKind::Queue);
        assert!(queue.saved.is_none());
    }
}
