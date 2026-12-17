use tauri::{AppHandle, Manager};

use crate::owl::{
    get_iri_property, get_literal_property, replace_all_property_literals, DbExecutor,
};

use super::executor::{interpolate_with_db, ExecutionContext};

type Result<T> = std::result::Result<T, String>;

/// Executes an automation_TemplateTask node: reads foundation:templateBody, interpolates
/// {{self.prop_iri}} placeholders against the execution control instance, and writes the
/// resolved string to the control instance's outputProperty.
///
/// outputProperty is required. Without it the task logs a clear warning and returns Ok — this
/// mirrors the behaviour of RequestTask/AgentTask (no write if not configured) and avoids
/// orphaned properties on the ontology.
// @story foundation:UserStory_1780759565315
// @ac foundation:AcceptanceCriterion_1780759546977
pub async fn execute_template_task(
    app: &AppHandle,
    node_iri: &str,
    ctx: &ExecutionContext,
) -> Result<String> {
    let executor = app.state::<DbExecutor>();

    let (template_body, output_prop_iri) = executor
        .read({
            let node_iri = node_iri.to_string();
            move |conn| {
                let body = get_literal_property(conn, &node_iri, "foundation:templateBody")
                    .map_err(|e| e.to_string())?
                    .unwrap_or_default();
                let output_prop = get_iri_property(conn, &node_iri, "foundation:outputProperty")
                    .map_err(|e| e.to_string())?;
                Ok((body, output_prop))
            }
        })
        .await?;

    let resolved = interpolate_with_db(&template_body, ctx, &executor).await;

    let Some(output_prop) = output_prop_iri else {
        crate::commands::log_backend(
            "warn",
            &format!(
                "[template_task] node {} has no outputProperty configured — result discarded",
                node_iri
            ),
        );
        return Ok(resolved);
    };

    let Some(control_iri) = ctx.get("self").cloned() else {
        crate::commands::log_backend(
            "warn",
            &format!(
                "[template_task] node {} — ctx[\"self\"] missing, cannot write to outputProperty",
                node_iri
            ),
        );
        return Ok(resolved);
    };

    let resolved_clone = resolved.clone();
    executor
        .write(move |conn| {
            write_template_output(conn, &control_iri, &output_prop, &resolved_clone)?;
            Ok(String::new())
        })
        .await
        .map_err(|error| {
            format!("[template_task] node {node_iri} failed to write outputProperty: {error}")
        })?;

    Ok(resolved)
}

fn write_template_output(
    conn: &mut crate::owl::Connection,
    control_iri: &str,
    output_prop: &str,
    resolved: &str,
) -> Result<()> {
    replace_all_property_literals(
        conn,
        control_iri,
        output_prop,
        &[resolved],
        "process_automation",
    )
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_output_persists_and_propagates_write_failure() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        write_template_output(&mut conn, "test:control", "test:output", "rendered").unwrap();
        assert_eq!(
            get_literal_property(&conn, "test:control", "test:output")
                .unwrap()
                .as_deref(),
            Some("rendered")
        );
        conn.execute_batch("PRAGMA query_only = ON").unwrap();
        let error = write_template_output(&mut conn, "test:control", "test:output", "replacement")
            .unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(
            get_literal_property(&conn, "test:control", "test:output")
                .unwrap()
                .as_deref(),
            Some("rendered")
        );
    }
}
