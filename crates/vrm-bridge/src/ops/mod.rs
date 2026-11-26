pub mod colors;
pub mod hair_acc;
pub mod params;
pub mod presets;
pub mod render;
pub mod state;
pub mod textures;

use anyhow::{bail, Result};
use serde_json::{json, Value};

pub fn dispatch_rpc(method: &str, params: &Value) -> Result<Value> {
    match method {
        "ping" => Ok(json!({
            "pong": true,
            "pid": std::process::id(),
            "frame": crate::frame_count(),
            "protocol_version": vrm_protocol::PROTOCOL_VERSION,
        })),
        "doctor" => state::doctor(),
        "status" => state::get_status(),
        "list_start_models" => state::list_start_models(),
        "open_start_model" => state::open_start_model(params),
        "create_avatar" => state::create_avatar(params),
        "open_vroid" => state::open_vroid(params),
        "save_vroid" => state::save_vroid(params),
        "close_model" => state::close_model(params),
        "clean_recents" => state::clean_recent_models(params),
        "undo" => state::history_step(params, "UndoAsync"),
        "redo" => state::history_step(params, "RedoAsync"),
        "quit" => state::quit_clean(params),

        "list_params" => params::list_params(params),
        "set_params" => params::set_params(params),
        "reset_params" => params::reset_params(params),
        "get_height" => params::get_height(),
        "set_height" => params::set_height(params),

        "list_presets" => presets::list_presets(params),
        "preset_thumbnails" => presets::preset_thumbnails(params),
        "apply_preset" => presets::apply_preset(params),
        "list_parts" => presets::list_parts(),
        "replace_part" => presets::replace_part(params),
        "save_custom_items" => presets::save_custom_items(params),
        "import_custom_item" => presets::import_custom_item(params),

        "list_colors" => colors::list_colors(params),
        "set_colors" => colors::set_colors(params),
        "list_textures" => textures::list_textures(params),
        "unlock_textures" => textures::unlock_textures(params),
        "export_texture" => textures::export_texture(params),
        "import_texture" => textures::import_texture(params),

        "list_hair_groups" => hair_acc::list_hair_groups(params),
        "edit_hair" => hair_acc::edit_hair(params),
        "list_hair_bones" => hair_acc::list_hair_bones(params),
        "generate_hair_bones" => hair_acc::generate_hair_bones(params),
        "list_accessories" => hair_acc::list_accessories(params),
        "edit_accessory" => hair_acc::edit_accessory(params),

        "list_expressions" => render::list_expressions(),
        "preview_expression" => render::preview_expression(params),
        "camera" => render::control_camera(params),
        "screenshot" => render::capture_screenshot(params),
        "decode_image" => render::decode_image_to_png(params),
        "set_preview_mode" => render::set_preview_mode(params),
        "export_vrm" => render::export_vrm(params),

        _ => bail!("UNKNOWN_METHOD: {method}"),
    }
}
