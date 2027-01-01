//! OpsPilot chat and the AI provider settings.

use tauri::AppHandle;
use serde::{Deserialize, Serialize};
use crate::ai_provider;
use crate::ai_config::{AiConfig, AiConfigManager};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct ChatMessage {
    pub(crate) role: String,
    pub(crate) content: String,
}

#[tauri::command]
pub(crate) async fn query_ai_chat(app: AppHandle, messages: Vec<ChatMessage>) -> Result<String, String> {
    let config = AiConfigManager::new(&app).load();
    if !config.enabled {
        return Err("AI features are disabled. Configure an AI endpoint in Settings.".into());
    }

    let msgs: Vec<ai_provider::ProviderMessage> = messages.into_iter()
        .map(|m| ai_provider::ProviderMessage { role: m.role, content: m.content })
        .collect();

    ai_provider::query_chat(&config, msgs).await
}

#[tauri::command]
pub(crate) async fn stream_ai_chat(app: AppHandle, messages: Vec<ChatMessage>, stream_id: Option<String>) -> Result<(), String> {
    let config = AiConfigManager::new(&app).load();
    if !config.enabled {
        return Err("AI features are disabled. Configure an AI endpoint in Settings.".into());
    }

    let msgs: Vec<ai_provider::ProviderMessage> = messages.into_iter()
        .map(|m| ai_provider::ProviderMessage { role: m.role, content: m.content })
        .collect();

    ai_provider::stream_chat(&app, stream_id.as_deref(), &config, msgs).await
}

#[tauri::command(async)]
pub(crate) fn load_ai_config(app: AppHandle) -> AiConfig {
    AiConfigManager::new(&app).load()
}

#[tauri::command]
pub(crate) fn save_ai_config(app: AppHandle, config: AiConfig) -> Result<(), String> {
    AiConfigManager::new(&app).save(&config)
}

#[tauri::command]
pub(crate) async fn test_ai_connection(app: AppHandle) -> Result<String, String> {
    let config = AiConfigManager::new(&app).load();
    let result = ai_provider::test_connection(&config).await?;
    serde_json::to_string(&result).map_err(|e| e.to_string())
}
