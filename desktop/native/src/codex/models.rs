use super::History;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, fs::File, io::Read};

fn speeds(tiers: &Value) -> Vec<Value> {
    let mut speeds = vec![json!({"id":"default","name":"标准","description":"标准速度与用量"})];
    speeds.extend(tiers.as_array().into_iter().flatten().filter_map(|tier| {
        let id = tier["id"].as_str().filter(|id| *id != "default")?;
        Some(json!({"id":id,"name":tier["name"].as_str().unwrap_or(id),
            "description":tier["description"].as_str().unwrap_or("")}))
    }));
    speeds
}

pub(crate) fn live_models(data: &[Value]) -> Result<Value> {
    let mut ids = HashSet::new();
    let mut models = Vec::new();
    for model in data.iter().filter(|model| model["hidden"] != true) {
        let id = model["model"]
            .as_str()
            .or_else(|| model["id"].as_str())
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .context("Codex 模型名称无效")?;
        ensure!(ids.insert(id), "Codex 模型目录存在重复项");
        let efforts: Vec<_> = model["supportedReasoningEfforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|level| level["reasoningEffort"].as_str())
            .collect();
        models.push(
            json!({"id":id,"name":model["displayName"].as_str().unwrap_or(id),
            "efforts":efforts,"defaultEffort":model["defaultReasoningEffort"],
            "speeds":speeds(&model["serviceTiers"])}),
        );
    }
    Ok(json!({"models":models,"fetchedAt":null,"source":"desktop-app-server"}))
}

fn cached_models(data: &Value, filename: &str) -> Value {
    let models: Vec<_> = data["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["visibility"] == "list")
        .filter_map(|model| {
            let id = model["slug"].as_str()?;
            let efforts: Vec<_> = model["supported_reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| level["effort"].as_str())
                .collect();
            Some(
                json!({"id":id,"name":model["display_name"].as_str().unwrap_or(id),
                "efforts":efforts,"defaultEffort":model["default_reasoning_level"],
                "speeds":speeds(&model["service_tiers"])}),
            )
        })
        .collect();
    json!({"models":models,"fetchedAt":data["fetched_at"],
        "source":if filename == "models_cache.json" {"codex-cache"} else {"desktop-cache"}})
}

impl History {
    fn model_cache(&self, name: &str) -> Result<Option<Value>> {
        let file = match File::open(self.home.join(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 8 * 1024 * 1024, "Codex 模型缓存过大");
        let data: Value = serde_json::from_slice(&bytes)?;
        ensure!(data["models"].is_array(), "Codex 模型缓存格式无效");
        Ok(Some(cached_models(&data, name)))
    }

    fn desktop_models(&self) -> Result<Option<Value>> {
        // The Desktop and CLI use different catalogs even for the same login.
        self.model_cache("models_cache.codex_work_desktop.json")
    }

    pub fn models(&self) -> Result<Value> {
        let desktop = match self.desktop_models() {
            Ok(Some(catalog)) => return Ok(catalog),
            other => other,
        };
        if let Some(catalog) = self.model_cache("models_cache.json")? {
            return Ok(catalog);
        }
        desktop?;
        Ok(json!({"models":[],"fetchedAt":null,"source":"unavailable"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{Duration, SystemTime},
    };

    #[test]
    fn model_cache_prefers_desktop_surface_and_reloads_without_restarting() -> Result<()> {
        let home = tempfile::tempdir()?;
        let history = History {
            home: home.path().to_owned(),
            host_key: "fixture".into(),
            global_cache: Default::default(),
            sidebar: Default::default(),
            db_cache: Default::default(),
            rollouts: Default::default(),
            replies: Default::default(),
        };
        let write = |name: &str, slug: &str, seconds: u64| -> Result<()> {
            let path = home.path().join(name);
            fs::write(&path, json!({"identity":"same-login","models":[
                {"slug":slug,"visibility":"list","supported_reasoning_levels":[{"effort":"new-effort"}]},
                {"slug":"hidden","visibility":"hide"},
            ]}).to_string())?;
            File::options().write(true).open(&path)?.set_times(
                std::fs::FileTimes::new()
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)),
            )?;
            Ok(())
        };
        let desktop = "models_cache.codex_work_desktop.json";
        write(desktop, "desktop-model", 100)?;
        write("models_cache.json", "newer-generic-model", 200)?;
        let current = history.models()?;
        assert_eq!(current["source"], "desktop-cache");
        assert_eq!(current["models"].as_array().unwrap().len(), 1);
        assert_eq!(current["models"][0]["id"], "desktop-model");
        assert_eq!(current["models"][0]["efforts"][0], "new-effort");
        write(desktop, "updated-desktop-model", 300)?;
        assert_eq!(
            history.models()?["models"][0]["id"],
            "updated-desktop-model"
        );
        // An explicitly empty desktop directory must not borrow the CLI's options.
        fs::write(home.path().join(desktop), r#"{"models":[]}"#)?;
        assert!(history.models()?["models"].as_array().unwrap().is_empty());
        fs::write(home.path().join(desktop), "{incomplete cache")?;
        assert_eq!(history.models()?["models"][0]["id"], "newer-generic-model");
        fs::remove_file(home.path().join(desktop))?;
        assert_eq!(history.models()?["models"][0]["id"], "newer-generic-model");
        Ok(())
    }

    #[test]
    fn live_model_catalog_keeps_native_options_and_never_invents_models() -> Result<()> {
        let catalog = live_models(&[
            json!({
                "id":"native-alias","model":"future-native-model","displayName":"Native supplied label",
                "hidden":false,"supportedReasoningEfforts":[{"reasoningEffort":"future-effort"}],
                "defaultReasoningEffort":"future-effort", "serviceTiers":[
                    {"id":"future-tier","name":"Native speed","description":"Native speed description"}
                ],
            }),
            json!({"model":"hidden","hidden":true}),
        ])?;
        assert_eq!(catalog["source"], "desktop-app-server");
        assert_eq!(catalog["models"].as_array().unwrap().len(), 1);
        assert_eq!(catalog["models"][0]["id"], "future-native-model");
        assert_eq!(catalog["models"][0]["efforts"][0], "future-effort");
        assert_eq!(catalog["models"][0]["speeds"][1]["id"], "future-tier");
        assert!(live_models(&[])?["models"].as_array().unwrap().is_empty());
        assert!(live_models(&[json!({"model":"same"}), json!({"model":"same"})]).is_err());
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn desktop_queries_live_even_with_old_cache_and_falls_back_only_on_failure() -> Result<()> {
    use crate::{codex_live::Desktop, codex_peer::Endpoint, codex_service::Options};
    use std::{fs, os::unix::fs::PermissionsExt};
    let home = tempfile::tempdir()?;
    let path = home.path();
    rusqlite::Connection::open(path.join("state_5.sqlite"))?.execute_batch(
        "CREATE TABLE threads(id TEXT,title TEXT,cwd TEXT,archived INTEGER,rollout_path TEXT,updated_at INTEGER);",
    )?;
    fs::write(
        path.join("models_cache.codex_work_desktop.json"),
        r#"{"models":[{"slug":"stale","visibility":"list"}]}"#,
    )?;
    let cli = path.join("fixture-cli");
    fs::write(
        &cli,
        r#"#!/bin/sh
while IFS= read -r message; do
  case "$message" in
    *'"method":"initialize"'*) printf '{"id":1,"result":{}}\n';;
    *'"method":"initialized"'*) :;;
    *'"method":"model/list"'*) cat "$CODEX_HOME/response";;
    *) exit 19;;
  esac
done
"#,
    )?;
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
    let options = Options {
        executable: Some(path.join("desktop")),
        ..Default::default()
    };
    let endpoint = Endpoint::discover(path, &options, true).unwrap();
    let desktop = Desktop::new(
        endpoint,
        History::open(path)?,
        Some(&cli),
        Default::default(),
    );
    let response = path.join("response");
    fs::write(
        &response,
        r#"{"id":2,"result":{"data":[{"model":"new-model","supportedReasoningEfforts":[{"reasoningEffort":"persistent"}]}]}}
"#,
    )?;
    let catalog = desktop.models().await?;
    assert_eq!(catalog["source"], "desktop-app-server");
    assert_eq!(catalog["models"][0]["id"], "new-model");
    crate::settings::model_change(
        &json!({"model":"new-model","effort":"persistent",
        "expectedModel":null,"expectedEffort":null}),
        &catalog,
    )?;
    fs::write(&response, "{\"id\":2,\"result\":{\"data\":[]}}\n")?;
    assert_eq!(desktop.models().await?["models"], json!([]));
    fs::write(&response, "{\"id\":2,\"error\":{\"code\":-32601}}\n")?;
    assert_eq!(desktop.models().await?["models"][0]["id"], "stale");
    Ok(())
}
