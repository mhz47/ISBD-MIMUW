use serde::{
    de::{Error, IgnoredAny},
    Deserialize, Deserializer, Serialize,
};
use serde_json::value::RawValue;

#[derive(Clone, Serialize)]
#[serde(untagged)]
pub enum QueryDefinition {
    Copy(CopyQuery),
    Select(SelectQuery),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueryShape<'a> {
    #[serde(borrow)]
    source_filepath: Option<&'a RawValue>,
    #[serde(borrow)]
    destination_table_name: Option<&'a RawValue>,
    #[serde(default, deserialize_with = "present")]
    table_name: Option<IgnoredAny>,
    #[serde(default, borrow, deserialize_with = "present")]
    column_clauses: Option<&'a RawValue>,
    #[serde(default, deserialize_with = "present")]
    where_clause: Option<IgnoredAny>,
    #[serde(default, deserialize_with = "present")]
    order_by_clause: Option<IgnoredAny>,
    #[serde(default, deserialize_with = "present")]
    limit_clause: Option<IgnoredAny>,
}

impl<'de> Deserialize<'de> for QueryDefinition {
    /// Selects the supported COPY or tableName-only SELECT shape and rejects unsupported clauses.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Inspect field presence first so unsupported SELECT clauses cannot be silently ignored.
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        let json = raw.get();
        if !json.starts_with('{') {
            return Err(D::Error::custom("queryDefinition must be a JSON object"));
        }
        let shape: QueryShape<'_> = serde_json::from_str(json).map_err(D::Error::custom)?;
        let copy_fields = [shape.source_filepath, shape.destination_table_name];
        let complete_copy = copy_fields
            .iter()
            .all(|field| field.is_some_and(|value| value.get().starts_with('"')));
        let projection_is_array = shape
            .column_clauses
            .map(|value| value.get().starts_with('['));

        // A complete COPY takes precedence over a bare tableName.
        match (complete_copy, projection_is_array) {
            (true, Some(true)) => Err(D::Error::custom(
                "queryDefinition contains both COPY and SELECT columnClauses",
            )),
            (true, _) => serde_json::from_str(json)
                .map(Self::Copy)
                .map_err(D::Error::custom),
            (false, _) if shape.table_name.is_some() => {
                if shape.column_clauses.is_some() {
                    return Err(D::Error::custom("SELECT columnClauses is unsupported"));
                }
                if shape.where_clause.is_some() {
                    return Err(D::Error::custom("SELECT whereClause is unsupported"));
                }
                if shape.order_by_clause.is_some() {
                    return Err(D::Error::custom("SELECT orderByClause is unsupported"));
                }
                if shape.limit_clause.is_some() {
                    return Err(D::Error::custom("SELECT limitClause is unsupported"));
                }
                serde_json::from_str(json)
                    .map(Self::Select)
                    .map_err(D::Error::custom)
            }
            _ if copy_fields.iter().any(Option::is_some) => serde_json::from_str(json)
                .map(Self::Copy)
                .map_err(D::Error::custom),
            _ => Err(D::Error::custom(
                "queryDefinition requires COPY sourceFilepath and destinationTableName or SELECT tableName",
            )),
        }
    }
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyQuery {
    pub(super) source_filepath: String,
    pub(super) destination_table_name: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) destination_columns: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) does_csv_contain_header: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectQuery {
    pub(super) table_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub(super) enum QueryStatus {
    Created,
    Planning,
    Running,
    Completed,
    Failed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuerySummary {
    pub(super) query_id: String,
    pub(super) status: QueryStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryInfo {
    #[serde(flatten)]
    pub(super) summary: QuerySummary,
    pub(super) query_definition: QueryDefinition,
    pub(super) is_result_available: bool,
}
