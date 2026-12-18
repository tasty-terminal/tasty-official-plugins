//! Minimal opt-in file preview setup. No changes are made on startup or cancel.
use std::{fs, io::ErrorKind, path::PathBuf};
use tasty_plugin_sdk::{
    HostHandle, Plugin, PluginEnv, PopupClosedCtx, PopupOpenCtx, PopupOpenResult,
    PopupSetContextCtx, bus::BusHandle,
};
use tasty_setup_panel::{Field, Labels, Panel, Value};

struct Preview {
    panel: Panel,
    preference: PathBuf,
}

impl Preview {
    fn fields(&self) -> Result<Vec<Field>, String> {
        let enabled = match fs::read_to_string(&self.preference) {
            Ok(value) if value == "on" => true,
            Ok(value) if value == "off" => false,
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e.to_string()),
            _ => return Err("Invalid preview preference".into()),
        };
        Ok(vec![Field {
            key: "auto_preview",
            label: "Preview files".into(),
            help: "Show a preview when opening a file.".into(),
            initial_status: None,
            value: Value::Toggle(enabled),
        }])
    }
}

impl Plugin for Preview {
    fn create_surface(
        &mut self,
        _: tasty_plugin_sdk::SurfaceCreateCtx,
    ) -> tasty_plugin_sdk::SurfaceResult {
        Default::default()
    }
    fn id(&self) -> &str {
        "org.example.preview"
    }
    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }
    fn on_start(&mut self, host: HostHandle, _: BusHandle) {
        tasty_setup_panel::declare(&host);
    }
    fn open_popup(&mut self, ctx: PopupOpenCtx) -> PopupOpenResult {
        if ctx.popup_id == tasty_setup_panel::ID {
            self.panel.open(ctx.instance_id, self.fields());
        }
        Default::default()
    }
    fn paint_popup(&mut self, ctx: PopupSetContextCtx) {
        if !self.panel.owns(ctx.params.instance_id) {
            return;
        }
        let labels = Labels {
            title: "File preview",
            description: "Choose how to open files.",
            apply: "Apply",
            close: "Close",
        };
        self.panel.paint(ctx, labels, |params| {
            let Some(value @ ("on" | "off")) = params["auto_preview"].as_str() else {
                return Err("Invalid selection".into());
            };
            fs::write(&self.preference, value).map_err(|e| e.to_string())?;
            Ok("Saved".into())
        });
    }
    fn on_popup_closed(&mut self, ctx: PopupClosedCtx) {
        self.panel.close(ctx.instance_id);
    }
}
fn main() -> Result<(), String> {
    let dir = PluginEnv::load()
        .map_err(|e| e.to_string())?
        .data_dir
        .ok_or("Missing plugin data directory")?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    tasty_plugin_sdk::run(Preview {
        panel: Panel::default(),
        preference: dir.join("preview-option"),
    })
    .map_err(|e| e.to_string())
}
