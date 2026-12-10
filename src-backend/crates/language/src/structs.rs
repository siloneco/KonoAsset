use std::collections::HashMap;

use model::preference::LanguageCode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LocalizationData {
    pub language: LanguageCode,
    pub data: HashMap<String, String>,
}

impl Default for LocalizationData {
    fn default() -> Self {
        Self {
            language: LanguageCode::EnUs,
            data: HashMap::new(),
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CustomLocalizationData {
    pub language: String,
    pub data: HashMap<String, String>,
}

impl From<CustomLocalizationData> for LocalizationData {
    fn from(data: CustomLocalizationData) -> Self {
        Self {
            language: LanguageCode::UserProvided(data.language.clone()),
            data: data.data,
        }
    }
}

#[derive(Debug, Serialize, Clone, specta::Type)]
pub struct CustomLanguageFileLoadResult {
    pub data: LocalizationData,
    pub missing_keys: Vec<String>,
    pub additional_keys: Vec<String>,
}

impl CustomLanguageFileLoadResult {
    pub fn new(
        data: LocalizationData,
        missing_keys: Vec<String>,
        additional_keys: Vec<String>,
    ) -> Self {
        Self {
            data,
            missing_keys,
            additional_keys,
        }
    }
}
