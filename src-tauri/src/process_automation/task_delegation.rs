use crate::ai::functions::delegation::TaskDelegation;
pub(super) use crate::ai::functions::delegation::SUBTASK_TOOL as TOOL_NAME;
use crate::ai::functions::ToolResult;
use crate::owl::{get_iri_property, get_literal_property, Connection, DbExecutor};
use serde_json::{json, Value};
use std::time::Duration;
use tauri::AppHandle;

const WAIT_LIMIT: Duration = Duration::from_secs(600);
const POLL_INTERVAL: Duration = Duration::from_secs(2);

fn failure(error: impl Into<String>) -> ToolResult {
    ToolResult { success: false, result: None, error: Some(error.into()), concept: None }
}

pub(super) async fn execute(
    delegation: &TaskDelegation,
    executor: &DbExecutor,
    app: Option<&AppHandle>,
    args: &Value,
) -> ToolResult {
    let Some(app) = app else {
        return failure("The specialist task scheduler is unavailable.");
    };
    let capability = delegation.clone();
    let arguments = args.clone();
    let handle = app.clone();
    let created = match executor.write(move |conn| {
        serde_json::to_string(&capability.create(conn, &arguments, Some(&handle)))
            .map_err(|error| error.to_string())
    }).await.and_then(|receipt| {
        serde_json::from_str::<ToolResult>(&receipt).map_err(|error| error.to_string())
    }) {
        Ok(created) => created,
        Err(error) => return failure(error),
    };
    if !created.success {
        return created;
    }
    let Some(task) = created.result.and_then(|v| v["results"][0].as_object().cloned()) else {
        return failure("The specialist task receipt is missing.");
    };
    let Some(child) = task.get("iri").and_then(Value::as_str).map(str::to_owned) else {
        return failure("The specialist task IRI is missing.");
    };

    let recipient = args["agent_iri"].as_str().unwrap_or_default().trim().to_owned();
    // Task creation commits through the existing scheduler notification path.
    // Poll by child IRI so completion cannot be attributed to a different task.
    let wait = async {
        loop {
            let task_iri = child.clone();
            let profile = delegation.clone();
            let assignee = recipient.clone();
            if let Some((status, result)) = executor.read(move |conn| {
                let outcome = read_outcome(conn, &task_iri)?;
                if outcome.is_some() {
                    profile.verify_return(conn, &task_iri, &assignee)?;
                }
                Ok(outcome)
            }).await? {
                return Ok::<_, String>((status, result));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    };
    match tokio::time::timeout(WAIT_LIMIT, wait).await {
        Ok(Ok((status, Some(result)))) if status == "foundation:Completed" && !result.trim().is_empty() => {
            let (summary, has_more) = crate::ai::functions::delegation::result_preview(&result);
            ToolResult {
                success: true,
                result: Some(json!({
                    "task_iri": child,
                    "objective_iri": task["objective_iri"],
                    "status": status,
                    "result": summary,
                    "has_more": has_more,
                    "result_property": "foundation:result"
                })),
                error: None,
                concept: None,
            }
        }
        Ok(Ok((status, result))) => {
            let detail = result.as_deref().filter(|text| !text.trim().is_empty()).unwrap_or("No result was recorded.");
            let (summary, more) = crate::ai::functions::delegation::result_preview(detail);
            let suffix = if more { " … [Full diagnostic in foundation:result]" } else { "" };
            failure(format!("Specialist task {child} ended with {status}: {summary}{suffix}"))
        }
        Ok(Err(error)) => failure(error),
        Err(_) => failure(format!(
            "Specialist task {child} is still pending. Its result was not verified. Repeating the same request reuses that task."
        )),
    }
}

pub(super) fn read_outcome(conn: &Connection, task: &str) -> Result<Option<(String, Option<String>)>, String> {
    let status = get_iri_property(conn, task, "foundation:hasStatus")
        .map_err(|error| error.to_string())?
        .ok_or("The specialist task is missing.")?;
    if !matches!(
        status.as_str(),
        "foundation:Completed" | "foundation:Rejected" | "foundation:Blocked"
            | "foundation:Cancelled" | "foundation:Status_1772570972069"
    ) {
        return Ok(None);
    }
    let result = get_literal_property(conn, task, "foundation:result")
        .map_err(|error| error.to_string())?;
    Ok(Some((status, result)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{Object, Triple};

    #[test]
    fn waits_for_the_selected_child_and_returns_only_its_terminal_result() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let status = |task, value: &str| Triple::new(task, "foundation:hasStatus", Object::Iri(value.into()));
        let result = |task, value: &str| Triple::new(task, "foundation:result", Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let pending = status("test:child", "foundation:InProgress");
        crate::eavto::store::assert_triples(&mut conn, &[
            pending.clone(),
            status("test:other_child", "foundation:Completed"),
            result("test:other_child", "Result of another specialist"),
        ], "test").unwrap();
        assert_eq!(read_outcome(&conn, "test:child").unwrap(), None);

        let measure = |name: &str, expression: &str| Triple::new(name, "foundation:aggregation", Object::Literal {
            value: expression.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let link = |property, target: &str| Triple::new("test:report", property, Object::Iri(target.into()));
        let amount = |entry, value| Triple::new(entry, "test:amount", Object::Integer(value));
        crate::eavto::store::assert_triples(&mut conn, &[
            measure("test:totalBrl", "SOMA({{test:brlItems}}.test:amount)"),
            measure("test:totalUsd", "SOMA({{test:usdItems}}.test:amount)"),
            link("test:brlItems", "test:entryA"), link("test:brlItems", "test:entryB"),
            link("test:usdItems", "test:entryC"),
            amount("test:entryA", 10), amount("test:entryB", 20), amount("test:entryC", 7),
            Triple::new("test:amount", "rdfs:range", Object::Iri("xsd:integer".into())),
        ], "test").unwrap();
        let total = |field| crate::owl::aggregation::evaluate_aggregation_for_instance(&conn, "test:report", field).unwrap();
        let report = format!("BRL {}; USD {}", total("test:totalBrl"), total("test:totalUsd"));
        assert_eq!(report, "BRL 30; USD 7");

        crate::eavto::store::retract_triples(&mut conn, &[pending], "test").unwrap();
        crate::eavto::store::assert_triples(&mut conn, &[
            status("test:child", "foundation:Completed"), result("test:child", &report),
        ], "test").unwrap();
        assert_eq!(read_outcome(&conn, "test:child").unwrap(),
            Some(("foundation:Completed".into(), Some(report))));
    }
}
