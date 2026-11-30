//! Retains model catalogs for the providers configured in the model picker.

use std::sync::Arc;

use codex_core::config::Config;
use codex_features::Feature;
use codex_login::AuthManager;
use codex_model_provider::create_model_provider;
use codex_models_manager::manager::RefreshStrategy;
use codex_models_manager::manager::SharedModelsManager;
use codex_protocol::openai_models::ModelPreset;

use crate::config_manager::ConfigManager;

struct ProviderCatalog {
    id: String,
    name: String,
    config: Config,
    models_manager: SharedModelsManager,
}

/// Retains a model catalog for each configured picker provider.
pub(crate) struct ModelCatalog {
    config_manager: ConfigManager,
    providers: Vec<ProviderCatalog>,
}

impl ModelCatalog {
    pub(crate) fn new(
        config_manager: ConfigManager,
        config: Arc<Config>,
        models_manager: SharedModelsManager,
        auth_manager: Option<Arc<AuthManager>>,
    ) -> Self {
        let providers = config
            .model_picker_providers
            .iter()
            .filter_map(|provider_id| {
                let info = if provider_id == &config.model_provider_id {
                    config.model_provider.clone()
                } else {
                    config.model_providers.get(provider_id)?.clone()
                };
                let mut provider_config = (*config).clone();
                provider_config.model_provider_id.clone_from(provider_id);
                provider_config.model_provider = info.clone();
                let provider_models_manager = if provider_id == &config.model_provider_id {
                    Arc::clone(&models_manager)
                } else {
                    create_model_provider(info.clone(), auth_manager.clone()).models_manager(
                        config.codex_home.to_path_buf(),
                        config.model_catalog.clone(),
                    )
                };
                provider_models_manager.set_api_key_model_discovery_enabled(
                    config.features.enabled(Feature::ApiKeyModelDiscovery),
                );
                Some(ProviderCatalog {
                    id: provider_id.clone(),
                    name: if info.name.is_empty() {
                        provider_id.clone()
                    } else {
                        info.name
                    },
                    config: provider_config,
                    models_manager: provider_models_manager,
                })
            })
            .collect();
        Self {
            config_manager,
            providers,
        }
    }

    pub(crate) async fn list_models(
        &self,
        refresh_strategy: RefreshStrategy,
    ) -> std::io::Result<Vec<ModelPreset>> {
        let mut models = Vec::new();
        for provider in &self.providers {
            self.config_manager
                .check_thread_model_provider(&provider.config)
                .await?;
            let mut provider_models = provider
                .models_manager
                .list_models(refresh_strategy, provider.config.http_client_factory())
                .await;
            for model in &mut provider_models {
                model.provider_id = Some(provider.id.clone());
                model.provider_name = Some(provider.name.clone());
            }
            models.extend(provider_models);
        }
        Ok(models)
    }
}
