# Integration setup

Register a window popup with `tasty_setup_panel::declare` on startup. Expose it as a Tools action with `kind = "open_popup"` and the plugin's own `<id>/setup` ID. Opening is always a user action. Package approval remains a separate host operation.

On open, read the current effective values for this plugin and pass them to `Panel::open`. Each Field has a stable request key, a localized label, localized help describing dependencies and effect, and a typed initial value. Text is passed verbatim. A toggle always sends "on" or "off". For new installations explicitly choose the safe default. Keep the profile path separate from instance-wide values.

Route each owned instance to `Panel::paint`. Its synchronous callback runs once after the completed frame and shares the CLI validation, storage and application code. It returns a localized success message or an error identifying completed steps and the failure. Keep retries idempotent and read back actual state on reentry. Closing discards the draft. Forward popup closed events to `Panel::close`. Plugins without the declaration need no changes.

See the Codex plugin for a profile path plus a shell toggle. A preview plugin can instead declare a toggle keyed `auto_preview`, initialized from its own settings. Its apply handler persists only that field to its own store.

## Running the preview example

Build with `cargo build --locked -p tasty-setup-panel --example preview`.
Place the resulting preview executable beside a copy of the [example manifest](examples/preview/tasty-plugin.toml) and its lang folder in a test plugin package. Use an isolated Tasty profile. After installing the package, open File preview from Tools. Enabling the checkbox and closing leaves the preference untouched. Apply writes on or off in the plugin data directory. Reopening reads that file. An invalid file shows an error and disables submission.
