use tauri::State;

use crate::eavto::query::{PropertyFilter, SortDirection, SortSpec};
use crate::eavto::DbExecutor;
use crate::owl::Individual;

const NOTIFICATION_CLASS: &str = "foundation:AINotification";
const HAS_STATUS: &str = "foundation:hasStatus";
const STATUS_PENDING: &str = "foundation:Pending";

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1777574458893
// @ac foundation:AcceptanceCriterion_1780781396495
// @story foundation:UserStory_1777574459082
// @ac foundation:AcceptanceCriterion_1780781396846
pub async fn notification__count_pending(executor: State<'_, DbExecutor>) -> Result<usize, String> {
    executor
        .read(move |conn| {
            let filters = [PropertyFilter::Compare(HAS_STATUS, STATUS_PENDING, "=")];
            let (_, total) = Individual::find_by_class_and_properties_with_options(
                conn,
                NOTIFICATION_CLASS,
                &filters,
                false,
                0,
                0,
                None,
            )
            .map_err(|e| e.to_string())?;
            Ok(total)
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1777574458893
// @ac foundation:AcceptanceCriterion_1780781396386
// @ac foundation:AcceptanceCriterion_1780781396455
// @story foundation:UserStory_1777574459082
// @ac foundation:AcceptanceCriterion_1780781396736
// @ac foundation:AcceptanceCriterion_1780781396771
// @ac foundation:AcceptanceCriterion_1780781396809
pub async fn notification__list_iris(
    status_iri: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<Vec<String>, String> {
    executor
        .read(move |conn| {
            let limit = limit.unwrap_or(20).clamp(1, 100);
            let offset = offset.unwrap_or_default();
            let filters: Vec<PropertyFilter> = status_iri
                .as_deref()
                .filter(|iri| !iri.is_empty())
                .map(|iri| PropertyFilter::Compare(HAS_STATUS, iri, "="))
                .into_iter()
                .collect();
            let sort = SortSpec {
                property_iri: "foundation:createdAt".into(),
                direction: SortDirection::Desc,
            };
            let (iris, _) = Individual::find_by_class_and_properties_with_options(
                conn,
                NOTIFICATION_CLASS,
                &filters,
                false,
                limit,
                offset,
                Some(&sort),
            )
            .map_err(|e| e.to_string())?;
            Ok(iris)
        })
        .await
}
