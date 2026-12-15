use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeletePolicy {
    #[default]
    Trash,
    Keep,
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchProfile {
    pub id: String,
    pub name: String,
    pub input_dir: String,
    pub output_dir: String,
    pub enabled: bool,
    #[serde(default)]
    pub delete_policy: DeletePolicy,
    #[serde(default)]
    pub tagging: TaggingConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TagSelectionMode {
    #[default]
    Single,
    Multiple,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CategoryLabel {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaggingConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub selection_mode: TagSelectionMode,
    #[serde(default)]
    pub labels: Vec<CategoryLabel>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClassificationModelType {
    #[default]
    Llm,
    Decision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSettings {
    #[serde(default)]
    pub model_type: ClassificationModelType,
    #[serde(default = "default_agent_base_url")]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub configured: bool,
    #[serde(default = "default_tag_concurrency")]
    pub concurrency: u8,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            model_type: ClassificationModelType::default(),
            base_url: default_agent_base_url(),
            model: String::new(),
            configured: false,
            concurrency: default_tag_concurrency(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Preview,
}

impl UpdateChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Preview => "preview",
        }
    }

    pub fn parse_loose(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stable" => Some(Self::Stable),
            "preview" => Some(Self::Preview),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSettings {
    #[serde(default)]
    pub channel: UpdateChannel,
    #[serde(default)]
    pub skipped_version: Option<String>,
    #[serde(default)]
    pub api_base_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub profiles: Vec<WatchProfile>,
    #[serde(default)]
    pub monitoring_paused: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub classification_paused: bool,
    #[serde(default = "default_mineru_base_url")]
    pub mineru_base_url: String,
    #[serde(default)]
    pub mineru_configured: bool,
    #[serde(default = "default_enabled_extensions")]
    pub enabled_extensions: Vec<String>,
    #[serde(default)]
    pub agent: AgentSettings,
    #[serde(default)]
    pub update: UpdateSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            monitoring_paused: false,
            // A brand-new user must explicitly start conversion after reviewing the
            // configured input/output pair. Persisted users keep their saved value.
            paused: true,
            classification_paused: true,
            mineru_base_url: default_mineru_base_url(),
            mineru_configured: false,
            enabled_extensions: default_enabled_extensions(),
            agent: AgentSettings::default(),
            update: UpdateSettings::default(),
        }
    }
}

pub fn default_enabled_extensions() -> Vec<String> {
    [
        "md", "doc", "docx", "docm", "xlsx", "xls", "xlsm", "xlsb", "ppt", "pps", "pot", "pptx",
        "pptm", "ppsx", "ppsm", "odt", "ods", "odp", "rtf", "epub", "html", "htm", "mhtml", "mht",
        "csv", "txt", "pdf", "png", "jpg", "jpeg", "webp", "bmp",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn default_mineru_base_url() -> String {
    "https://mineru.net/api/v4".to_string()
}

fn default_agent_base_url() -> String {
    "https://api.openai.com/v1".to_string()
}

fn default_tag_concurrency() -> u8 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConversionEngine {
    Anydoc,
    Copy,
    Anytomd,
    Mineru,
}

impl ConversionEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Anydoc => "anydoc",
            Self::Copy => "copy",
            Self::Anytomd => "anytomd",
            Self::Mineru => "mineru",
        }
    }
}

impl TryFrom<&str> for ConversionEngine {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "anydoc" => Ok(Self::Anydoc),
            "copy" => Ok(Self::Copy),
            "anytomd" => Ok(Self::Anytomd),
            "mineru" => Ok(Self::Mineru),
            _ => anyhow::bail!("未知转换引擎：{value}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    WaitingStable,
    Queued,
    Converting,
    WaitingParts,
    WaitingMineru,
    Uploading,
    Processing,
    Downloading,
    Completed,
    Failed,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WaitingStable => "waiting_stable",
            Self::Queued => "queued",
            Self::Converting => "converting",
            Self::WaitingParts => "waiting_parts",
            Self::WaitingMineru => "waiting_mineru",
            Self::Uploading => "uploading",
            Self::Processing => "processing",
            Self::Downloading => "downloading",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

impl TryFrom<&str> for JobStatus {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "waiting_stable" => Ok(Self::WaitingStable),
            "queued" => Ok(Self::Queued),
            "converting" => Ok(Self::Converting),
            "waiting_parts" => Ok(Self::WaitingParts),
            "waiting_mineru" => Ok(Self::WaitingMineru),
            "uploading" => Ok(Self::Uploading),
            "processing" => Ok(Self::Processing),
            "downloading" => Ok(Self::Downloading),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            _ => anyhow::bail!("未知任务状态：{value}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Document,
    MineruPart,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MinerUPartMode {
    PageRanges,
    SplitPdf,
}

impl MinerUPartMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PageRanges => "page_ranges",
            Self::SplitPdf => "split_pdf",
        }
    }
}

impl TryFrom<&str> for MinerUPartMode {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "page_ranges" => Ok(Self::PageRanges),
            "split_pdf" => Ok(Self::SplitPdf),
            _ => anyhow::bail!("未知 MinerU 分片方式：{value}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    pub id: String,
    pub kind: TaskKind,
    pub parent_task_id: Option<String>,
    pub part_index: Option<i64>,
    pub part_count: Option<i64>,
    pub page_start: Option<i64>,
    pub page_end: Option<i64>,
    pub part_mode: Option<MinerUPartMode>,
    pub part_completed_count: Option<i64>,
    pub part_failed_count: Option<i64>,
    pub profile_id: String,
    pub source_path: String,
    pub relative_path: String,
    pub source_hash: Option<String>,
    pub source_size: Option<i64>,
    pub source_modified_ms: Option<i64>,
    pub engine: ConversionEngine,
    pub status: JobStatus,
    pub output_path: Option<String>,
    #[serde(default, skip_serializing)]
    pub output_hash: Option<String>,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub error_title: Option<String>,
    pub error_suggestion: Option<String>,
    pub mineru_batch_id: Option<String>,
    pub mineru_data_id: Option<String>,
    pub mineru_state: Option<String>,
    pub mineru_extracted_pages: Option<i64>,
    pub mineru_total_pages: Option<i64>,
    pub mineru_started_at: Option<String>,
    pub updated_at: String,
    pub tag_job_id: Option<String>,
    pub tag_status: Option<TagJobStatus>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct MinerUPartRecord {
    pub id: String,
    pub parent_task_id: String,
    pub source_hash: String,
    pub part_index: i64,
    pub part_count: i64,
    pub page_start: i64,
    pub page_end: i64,
    pub mode: MinerUPartMode,
    pub status: JobStatus,
    pub error: Option<String>,
    pub mineru_batch_id: Option<String>,
    pub mineru_data_id: Option<String>,
    pub mineru_state: Option<String>,
    pub mineru_extracted_pages: Option<i64>,
    pub mineru_total_pages: Option<i64>,
    pub mineru_started_at: Option<String>,
    pub artifact_ready: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TagJobStatus {
    Queued,
    Reading,
    Writing,
    Completed,
    Failed,
    Outdated,
    Cancelled,
}

impl TagJobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Reading => "reading",
            Self::Writing => "writing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Outdated => "outdated",
            Self::Cancelled => "cancelled",
        }
    }
}

impl TryFrom<&str> for TagJobStatus {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "queued" => Ok(Self::Queued),
            "reading" => Ok(Self::Reading),
            "writing" => Ok(Self::Writing),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "outdated" => Ok(Self::Outdated),
            "cancelled" => Ok(Self::Cancelled),
            _ => anyhow::bail!("未知分类任务状态：{value}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagJobRecord {
    pub id: String,
    pub profile_id: String,
    pub markdown_path: String,
    pub relative_path: String,
    pub status: TagJobStatus,
    pub content_hash: Option<String>,
    pub schema_hash: String,
    pub result_json: Option<String>,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub error_title: Option<String>,
    pub error_suggestion: Option<String>,
    pub read_bytes: i64,
    pub total_bytes: i64,
    pub api_calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaggingImpact {
    pub discovered: usize,
    pub new_files: usize,
    pub affected: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Dashboard {
    pub settings: AppSettings,
    pub tasks: Vec<TaskRecord>,
    pub tag_jobs: Vec<TagJobRecord>,
    pub task_total: usize,
    pub tag_job_total: usize,
    pub runtime_error: Option<String>,
    pub tag_runtime_error: Option<String>,
    pub index_runtime_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthLevel {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheck {
    pub id: String,
    pub title: String,
    pub level: HealthLevel,
    pub detail: String,
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCounts {
    pub conversion_pending: usize,
    pub conversion_active: usize,
    pub conversion_waiting_mineru: usize,
    pub conversion_failed: usize,
    pub classification_pending: usize,
    pub classification_active: usize,
    pub classification_failed: usize,
    pub classification_outdated: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthReport {
    pub app_version: String,
    pub checked_at: String,
    pub overall: HealthLevel,
    pub checks: Vec<HealthCheck>,
    pub counts: HealthCounts,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_agent_settings_default_to_llm_and_preserve_connection() {
        let agent: AgentSettings = serde_json::from_value(serde_json::json!({
            "baseUrl": "https://example.com/v1", "model": "existing-model",
            "configured": true, "concurrency": 3
        }))
        .unwrap();
        assert_eq!(agent.model_type, ClassificationModelType::Llm);
        assert_eq!(agent.model, "existing-model");
        assert_eq!(agent.concurrency, 3);
        let decision = AgentSettings {
            model_type: ClassificationModelType::Decision,
            ..agent
        };
        let serialized = serde_json::to_value(&decision).unwrap();
        assert_eq!(serialized["modelType"], "decision");
        let restored: AgentSettings = serde_json::from_value(serialized).unwrap();
        assert_eq!(restored.model_type, ClassificationModelType::Decision);
        assert_eq!(restored.base_url, "https://example.com/v1");
    }
}
