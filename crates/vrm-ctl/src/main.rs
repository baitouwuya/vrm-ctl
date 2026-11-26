#![recursion_limit = "512"]

mod cli;
mod client;
mod mcp;
mod platform;
mod review;
mod spec;

use anyhow::{anyhow, bail, Result};
use clap::Parser;
use cli::{
    load_json_from_path, load_json_str_or_at_file, parse_crop_rect, parse_float_tuple,
    parse_kv_value, Cli, Commands,
};
use client::{ensure_connected, find_vroid_exe, find_vroid_pids};
use review::{
    build_comparison_sheet, build_preset_sheet, build_review_sheet, comparison_to_json,
    preset_sheet_to_json, review_to_json, CaptureRenderOpts,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static OUT_JSON_PATH: OnceLock<PathBuf> = OnceLock::new();

fn print_output(val: &Value, _as_json: bool) -> Result<()> {
    let serialized = serde_json::to_string_pretty(val)?;
    if let Some(out_path) = OUT_JSON_PATH.get() {
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(out_path, serialized.as_bytes())?;
    }
    println!("{serialized}");
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(ref p) = cli.out_json {
        let _ = OUT_JSON_PATH.set(p.clone());
    }

    match cli.command {
        Commands::Mcp { auto_launch } => {
            return mcp::run_mcp_stdio(auto_launch || cli.auto_launch);
        }
        Commands::Status => {
            let pids = find_vroid_pids();
            if pids.is_empty() && !cli.auto_launch {
                let exe = find_vroid_exe().ok().map(|p| p.display().to_string());
                let info = json!({
                    "running": false,
                    "vroid_exe": exe,
                    "platform": std::env::consts::OS,
                    "cli_version": env!("CARGO_PKG_VERSION"),
                    "cli_protocol_version": vrm_protocol::PROTOCOL_VERSION,
                    "hint": "Run `vrm-ctl launch` to start VRoid Studio and attach the bridge."
                });
                return print_output(&info, cli.json);
            }
            if cli.pid.is_none() && !cli.auto_launch {
                if let Some(report) = client::unbridged_running_status_report(&pids) {
                    return print_output(&report, cli.json);
                }
            }
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let mut res = client.call("status", json!({}))?;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("cli_protocol_version".into(), json!(vrm_protocol::PROTOCOL_VERSION));
                obj.insert("bridge_protocol_version".into(), json!(client.bridge_protocol_version));
                obj.insert("protocol_compatible".into(), json!(client.protocol_compatible()));
            }
            return print_output(&res, cli.json);
        }
        Commands::Doctor => {
            let res = run_doctor(cli.pid, cli.auto_launch)?;
            return print_output(&res, cli.json);
        }
        Commands::Launch {
            create,
            open,
            new_instance,
        } => {
            let target_pid = if new_instance {
                Some(client::launch_vroid_process(None)?)
            } else {
                cli.pid
            };
            let mut client = ensure_connected(target_pid, true)?;
            let mut res = client.call("status", json!({}))?;
            if let Some(variant) = create {
                res = client.call(
                    "create_avatar",
                    json!({ "variant": variant, "force": true }),
                )?;
            } else if let Some(path) = open {
                res = client.call(
                    "open_vroid",
                    json!({ "path": path.to_string_lossy(), "force": true }),
                )?;
            }
            res["pid"] = json!(client.pid);
            return print_output(&res, cli.json);
        }
        Commands::StartModels => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call("list_start_models", json!({}))?;
            return print_output(&res, cli.json);
        }
        Commands::OpenStartModel {
            name,
            group,
            index,
            force,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "open_start_model",
                json!({ "name": name, "group": group, "index": index, "force": force }),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::CleanRecents {
            all,
            pattern,
            keep_missing,
            keep_temp,
        } => {
            let pids = find_vroid_pids();
            if !pids.is_empty() {
                let mut client = ensure_connected(cli.pid, false)?;
                let res = client.call(
                    "clean_recents",
                    json!({
                        "clear_all": all,
                        "pattern": pattern,
                        "remove_missing": !keep_missing,
                        "remove_temp": !keep_temp,
                    }),
                )?;
                return print_output(&res, cli.json);
            }
            // Offline cleanup when VRoid Studio is not running!
            let res = offline_clean_recents(all, pattern.as_deref(), !keep_missing, !keep_temp)?;
            return print_output(&res, cli.json);
        }
        Commands::Create { variant, no_force } => {
            let mut client = ensure_connected(cli.pid, true)?;
            let res = client.call(
                "create_avatar",
                json!({ "variant": variant, "force": !no_force }),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Open {
            path,
            no_force,
            ephemeral,
            track_recent,
        } => {
            let mut client = ensure_connected(cli.pid, true)?;
            let mut req = json!({
                "path": path.to_string_lossy(),
                "force": !no_force,
            });
            if ephemeral {
                req["track_recent"] = json!(false);
            } else if track_recent {
                req["track_recent"] = json!(true);
            }
            let res = client.call("open_vroid", req)?;
            return print_output(&res, cli.json);
        }
        Commands::Save {
            path,
            no_overwrite,
            ephemeral,
            track_recent,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let mut p = json!({ "overwrite": !no_overwrite });
            if let Some(pb) = path {
                p["path"] = json!(pb.to_string_lossy());
            }
            if ephemeral {
                p["track_recent"] = json!(false);
            } else if track_recent {
                p["track_recent"] = json!(true);
            }
            let res = client.call(
                "save_vroid",
                spec::attach_expected_model(p, cli.expected_model.as_deref()),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Close { no_force } => {
            let mut client = ensure_connected(cli.pid, false)?;
            let res = client.call("close_model", json!({ "force": !no_force }))?;
            return print_output(&res, cli.json);
        }
        Commands::Undo { steps } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "undo",
                spec::attach_expected_model(
                    json!({ "steps": steps }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Redo { steps } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "redo",
                spec::attach_expected_model(
                    json!({ "steps": steps }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Quit { discard, grace_ms } => {
            let client = ensure_connected(cli.pid, false)?;
            let res = if let Some(ms) = grace_ms {
                client.quit_with_fallback_grace(
                    discard,
                    std::time::Duration::from_millis(ms.clamp(200, 30_000)),
                )?
            } else {
                client.quit_with_fallback(discard)?
            };
            return print_output(&res, cli.json);
        }
        Commands::Params {
            domain,
            domain_flag,
            category,
            search,
            scope,
            all_aliases,
            non_zero,
        } => {
            let domain = domain_flag
                .or(domain)
                .unwrap_or_else(|| "face".to_string());
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "list_params",
                spec::attach_expected_model(
                    json!({
                        "domain": domain,
                        "category": category,
                        "search": search,
                        "scope": scope,
                        "unique_only": !all_aliases,
                        "non_zero_only": non_zero,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Set {
            domain,
            overdrive,
            file,
            changes_json,
            assignments,
        } => {
            let changes = if let Some(fp) = file {
                load_json_from_path(&fp)?
            } else if let Some(cj) = changes_json {
                load_json_str_or_at_file(&cj)?
            } else {
                if assignments.is_empty() {
                    bail!("Provide one or more `ID=VALUE` pairs, `--file changes.json`, or `--changes-json`");
                }
                if assignments.len() == 1 && assignments[0].starts_with('@') {
                    load_json_str_or_at_file(&assignments[0])?
                } else {
                    let mut list = Vec::new();
                    for pair in assignments {
                        let (k, v) = pair.split_once('=').ok_or_else(|| {
                            anyhow!("Invalid assignment '{pair}'; expected KEY=VALUE")
                        })?;
                        list.push(json!({
                            "id": k.trim(),
                            "value": parse_kv_value(v.trim()),
                        }));
                    }
                    Value::Array(list)
                }
            };
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "set_params",
                spec::attach_expected_model(
                    json!({
                        "domain": domain,
                        "allow_overdrive": overdrive,
                        "changes": changes,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Reset {
            domain,
            category,
            ids,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let mut p = json!({ "domain": domain, "category": category });
            if !ids.is_empty() {
                p["ids"] = json!(ids);
            }
            p = spec::attach_expected_model(p, cli.expected_model.as_deref());
            let res = client.call("reset_params", p)?;
            return print_output(&res, cli.json);
        }
        Commands::Height { cm, tolerance_cm } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = if let Some(target_cm) = cm {
                client.call(
                    "set_height",
                    spec::attach_expected_model(
                        json!({ "cm": target_cm, "tolerance_cm": tolerance_cm }),
                        cli.expected_model.as_deref(),
                    ),
                )?
            } else {
                client.call("get_height", json!({}))?
            };
            return print_output(&res, cli.json);
        }
        Commands::Presets {
            area,
            area_flag,
            category,
            search,
            custom,
            offset,
            limit,
        } => {
            let area = area_flag.or(area).unwrap_or_else(|| "face".to_string());
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "list_presets",
                spec::attach_expected_model(
                    json!({
                        "area": area,
                        "category": category,
                        "search": search,
                        "include_custom": custom,
                        "offset": offset,
                        "limit": limit,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::PresetSheet {
            area,
            area_flag,
            category,
            search,
            indices,
            custom,
            offset,
            limit,
            tile_size,
            out,
        } => {
            let area = area_flag.or(area).unwrap_or_else(|| "face".to_string());
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let mut req = json!({
                "area": area,
                "category": category,
                "search": search,
                "include_custom": custom,
                "offset": offset,
                "limit": limit,
            });
            if !indices.is_empty() {
                req["indices"] = json!(indices);
            }
            let sheet = build_preset_sheet(&mut client, req, tile_size, Some(&out))?;
            let res = preset_sheet_to_json(&sheet, Some(&out));
            return print_output(&res, cli.json);
        }
        Commands::ApplyPreset {
            preset_id,
            area,
            category,
            index,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "apply_preset",
                spec::attach_expected_model(
                    json!({
                        "preset_id": preset_id,
                        "area": area,
                        "category": category,
                        "index": index,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Parts {
            import,
            save_custom,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = if let Some(imp) = import {
                client.call(
                    "import_custom_item",
                    spec::attach_expected_model(
                        json!({ "path": imp.to_string_lossy() }),
                        cli.expected_model.as_deref(),
                    ),
                )?
            } else if save_custom {
                client.call(
                    "save_custom_items",
                    spec::attach_expected_model(json!({}), cli.expected_model.as_deref()),
                )?
            } else {
                client.call("list_parts", json!({}))?
            };
            return print_output(&res, cli.json);
        }
        Commands::Colors { search, all } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "list_colors",
                spec::attach_expected_model(
                    json!({
                        "search": search,
                        "available_only": !all,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::SetColor {
            file,
            ignore_unavailable,
            assignments,
        } => {
            let changes = if let Some(fp) = file {
                load_json_from_path(&fp)?
            } else {
                if assignments.is_empty() {
                    bail!("Provide one or more `COLOR_ID=#RRGGBB` pairs or `--file colors.json`");
                }
                if assignments.len() == 1 && assignments[0].starts_with('@') {
                    load_json_str_or_at_file(&assignments[0])?
                } else {
                    let mut arr = Vec::new();
                    for pair in assignments {
                        let (k, v) = pair.split_once('=').ok_or_else(|| {
                            anyhow!("Invalid color assignment '{pair}'; expected ID=#HEX")
                        })?;
                        arr.push(json!({ "id": k.trim(), "color": v.trim() }));
                    }
                    Value::Array(arr)
                }
            };
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "set_colors",
                spec::attach_expected_model(
                    json!({
                        "changes": changes,
                        "ignore_unavailable": ignore_unavailable,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Textures {
            slot,
            unlock,
            shared_hair,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "list_textures",
                spec::attach_expected_model(
                    json!({
                        "slot": slot,
                        "unlock": unlock,
                        "per_hair_category": !shared_hair,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::UnlockTextures { slot, shared_hair } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "unlock_textures",
                spec::attach_expected_model(
                    json!({
                        "slot": slot,
                        "per_hair_category": !shared_hair,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::ExportTexture {
            slot,
            unlock,
            include_skin_masks,
            transferable_id,
            image_id,
            node_id,
            out,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = spec::export_texture_slot(
                &mut client,
                spec::attach_expected_model(
                    json!({
                        "slot": slot,
                        "unlock": unlock,
                        "include_skin_masks": include_skin_masks,
                        "transferable_id": transferable_id,
                        "image_id": image_id,
                        "node_id": node_id,
                        "path": out.to_string_lossy(),
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::ImportTexture {
            slot,
            unlock,
            include_skin_masks,
            add_layer,
            transferable_id,
            image_id,
            node_id,
            input,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = spec::import_texture_slot(
                &mut client,
                spec::attach_expected_model(
                    json!({
                        "slot": slot,
                        "unlock": unlock,
                        "include_skin_masks": include_skin_masks,
                        "add_layer": add_layer,
                        "transferable_id": transferable_id,
                        "image_id": image_id,
                        "node_id": node_id,
                        "path": input.to_string_lossy(),
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Hair {
            category,
            action,
            node_id,
            scale,
            pos,
            rot,
            visible,
            name,
            color,
            count,
            edge,
            file,
            assignments,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let has_edit_flags = scale.is_some()
                || pos.is_some()
                || rot.is_some()
                || visible.is_some()
                || name.is_some()
                || color.is_some()
                || file.is_some()
                || !assignments.is_empty();
            let eff_action = if action == "list" && has_edit_flags {
                "set_params"
            } else {
                action.as_str()
            };

            let res = match eff_action {
                "list" => client.call(
                    "list_hair_groups",
                    spec::attach_expected_model(
                        json!({ "category": category, "node_id": node_id }),
                        cli.expected_model.as_deref(),
                    ),
                )?,
                "add-procedural" | "add_procedural" => client.call(
                    "edit_hair",
                    spec::attach_expected_model(
                        json!({ "category": category, "action": "add_procedural" }),
                        cli.expected_model.as_deref(),
                    ),
                )?,
                "remove" => client.call(
                    "edit_hair",
                    spec::attach_expected_model(
                        json!({ "category": category, "action": "remove", "node_id": node_id }),
                        cli.expected_model.as_deref(),
                    ),
                )?,
                "create-material" | "create_material" => client.call(
                    "edit_hair",
                    spec::attach_expected_model(
                        json!({ "category": category, "action": "create_material", "node_id": node_id }),
                        cli.expected_model.as_deref(),
                    ),
                )?,
                "duplicate-material" | "duplicate_material" => client.call(
                    "edit_hair",
                    spec::attach_expected_model(
                        json!({ "category": category, "action": "duplicate_material", "node_id": node_id }),
                        cli.expected_model.as_deref(),
                    ),
                )?,
                "set" | "set-params" | "set_params" => {
                    let mut p = json!({
                        "category": category,
                        "action": "set_params",
                        "node_id": node_id,
                    });
                    if let Some(sc) = scale {
                        p["scale"] = json!(parse_float_tuple(&sc, 3, "scale")?);
                    }
                    if let Some(ps) = pos {
                        p["position"] = json!(parse_float_tuple(&ps, 3, "pos")?);
                    }
                    if let Some(rt) = rot {
                        p["rotation"] = json!(parse_float_tuple(&rt, 4, "rot")?);
                    }
                    if let Some(v) = visible {
                        p["visible"] = json!(v);
                    }
                    if let Some(nm) = name {
                        p["name"] = json!(nm);
                    }
                    if let Some(c) = color {
                        p["color"] = json!(c);
                    }
                    let mut changes_map = serde_json::Map::new();
                    if let Some(fp) = file {
                        if let Some(obj) = load_json_from_path(&fp)?.as_object() {
                            for (k, v) in obj {
                                changes_map.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    for pair in assignments {
                        let (k, v) = pair
                            .split_once('=')
                            .ok_or_else(|| anyhow!("Invalid hair assignment '{pair}'; expected KEY=VALUE"))?;
                        changes_map.insert(k.trim().to_string(), parse_kv_value(v.trim()));
                    }
                    if !changes_map.is_empty() {
                        p["changes"] = Value::Object(changes_map);
                    }
                    p = spec::attach_expected_model(p, cli.expected_model.as_deref());
                    client.call("edit_hair", p)?
                }
                "list-bones" | "list_bones" => {
                    client.call(
                        "list_hair_bones",
                        spec::attach_expected_model(
                            json!({ "category": category }),
                            cli.expected_model.as_deref(),
                        ),
                    )?
                }
                "generate-bones" | "generate_bones" => client.call(
                    "generate_hair_bones",
                    spec::attach_expected_model(
                        json!({ "category": category, "count": count, "edge": edge }),
                        cli.expected_model.as_deref(),
                    ),
                )?,
                other => bail!("Unknown hair action '{other}'"),
            };
            return print_output(&res, cli.json);
        }
        Commands::Accessories {
            action,
            template_id,
            instance_id,
            visible,
            bone,
            pos,
            scale,
            rot,
            file,
            assignments,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let has_cfg = visible.is_some()
                || bone.is_some()
                || pos.is_some()
                || scale.is_some()
                || rot.is_some()
                || file.is_some()
                || !assignments.is_empty();
            let eff_action = if action == "list" && has_cfg && instance_id.is_some() {
                "configure"
            } else {
                action.as_str()
            };
            let res = if eff_action == "list" {
                client.call("list_accessories", json!({ "include_templates": true }))?
            } else {
                let mut req = json!({
                    "action": eff_action,
                    "template_id": template_id,
                    "instance_id": instance_id,
                });
                if let Some(v) = visible {
                    req["visible"] = json!(v);
                }
                if let Some(b) = bone {
                    req["bone_index"] = json!(b);
                }
                if let Some(ps) = pos {
                    req["position"] = json!(parse_float_tuple(&ps, 3, "pos")?);
                }
                if let Some(sc) = scale {
                    req["scale"] = json!(parse_float_tuple(&sc, 3, "scale")?);
                }
                if let Some(rt) = rot {
                    req["rotation"] = json!(parse_float_tuple(&rt, 4, "rot")?);
                }
                let mut shape_map = serde_json::Map::new();
                if let Some(fp) = file {
                    if let Some(obj) = load_json_from_path(&fp)?.as_object() {
                        for (k, v) in obj {
                            shape_map.insert(k.clone(), v.clone());
                        }
                    }
                }
                for pair in assignments {
                    let (k, v) = pair
                        .split_once('=')
                        .ok_or_else(|| anyhow!("Invalid shape assignment '{pair}'"))?;
                    shape_map.insert(k.trim().to_string(), parse_kv_value(v.trim()));
                }
                if !shape_map.is_empty() {
                    req["shape"] = Value::Object(shape_map);
                }
                client.call(
                    "edit_accessory",
                    spec::attach_expected_model(req, cli.expected_model.as_deref()),
                )?
            };
            return print_output(&res, cli.json);
        }
        Commands::Expression { expression } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = if let Some(expr) = expression {
                client.call(
                    "preview_expression",
                    spec::attach_expected_model(
                        json!({ "expression": expr }),
                        cli.expected_model.as_deref(),
                    ),
                )?
            } else {
                client.call("list_expressions", json!({}))?
            };
            return print_output(&res, cli.json);
        }
        Commands::Camera { region, angle } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call("camera", json!({ "region": region, "angle": angle }))?;
            return print_output(&res, cli.json);
        }
        Commands::Screenshot {
            out,
            view,
            size,
            ortho,
            fov,
            yaw,
            pitch,
            zoom,
            y_offset,
            transparent,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let mut req = json!({
                "view": view,
                "size": size,
                "ortho": ortho,
                "transparent": transparent,
                "path": out.to_string_lossy(),
                "return_base64": false,
            });
            if let Some(f) = fov {
                req["fov"] = json!(f);
            }
            if let Some(y) = yaw {
                req["yaw"] = json!(y);
            }
            if let Some(p) = pitch {
                req["pitch"] = json!(p);
            }
            if let Some(z) = zoom {
                req["zoom"] = json!(z);
            }
            if let Some(yo) = y_offset {
                req["y_offset"] = json!(yo);
            }
            req = spec::attach_expected_model(req, cli.expected_model.as_deref());
            let res = client.call("screenshot", req)?;
            return print_output(&res, cli.json);
        }
        Commands::Review {
            out,
            views,
            tile_size,
            ortho,
            fov,
            zoom,
            y_offset,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let opts = CaptureRenderOpts {
                ortho,
                fov,
                zoom,
                y_offset,
                transparent: false,
            };
            let sheet = build_review_sheet(&mut client, &views, tile_size, &opts, Some(&out))?;
            let res = review_to_json(&sheet, Some(&out), false);
            return print_output(&res, cli.json);
        }
        Commands::Compare {
            reference,
            crop,
            view,
            tile_size,
            perspective,
            fov,
            zoom,
            y_offset,
            out,
        } => {
            let crop_rect = crop.as_deref().map(parse_crop_rect).transpose()?;
            let opts = CaptureRenderOpts {
                ortho: !perspective,
                fov,
                zoom,
                y_offset,
                transparent: true,
            };
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let sheet = build_comparison_sheet(
                &mut client,
                &reference,
                crop_rect,
                &view,
                tile_size,
                &opts,
                Some(&out),
            )?;
            let res = comparison_to_json(&sheet, Some(&out));
            return print_output(&res, cli.json);
        }
        Commands::ExportVrm {
            out,
            vrm_version,
            title,
            author,
            shrink_texture,
            mesh_optimization,
            hair_combination,
            no_overwrite,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(
                "export_vrm",
                spec::attach_expected_model(
                    json!({
                        "path": out.to_string_lossy(),
                        "version": vrm_version,
                        "title": title,
                        "author": author,
                        "shrink_texture": shrink_texture,
                        "mesh_optimization": mesh_optimization,
                        "hair_combination": hair_combination,
                        "overwrite": !no_overwrite,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::TransparentTexture {
            categories,
            unlock,
            verify,
            include_skin_masks,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = spec::make_transparent_texture(
                &mut client,
                spec::attach_expected_model(
                    json!({
                        "categories": categories,
                        "unlock": unlock,
                        "verify": verify,
                        "include_skin_masks": include_skin_masks,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Audit {
            categories,
            vrm_path,
            unlock,
            include_skin_masks,
            assert_transparent,
            assert_opaque,
            assert_vrm_opaque,
            expected_skin_hex,
            skin_channel_tolerance,
            expected_height_cm,
            height_tolerance_cm,
            assert_vrm_t_pose,
        } => {
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = spec::audit_character(
                &mut client,
                spec::attach_expected_model(
                    json!({
                        "categories": categories,
                        "vrm_path": vrm_path.map(|path| path.to_string_lossy().into_owned()),
                        "unlock": unlock,
                        "include_skin_masks": include_skin_masks,
                        "assert_transparent": assert_transparent,
                        "assert_opaque": assert_opaque,
                        "assert_vrm_opaque": assert_vrm_opaque,
                        "expected_skin_hex": expected_skin_hex,
                        "skin_channel_tolerance": skin_channel_tolerance,
                        "expected_height_cm": expected_height_cm,
                        "height_tolerance_cm": height_tolerance_cm,
                        "assert_vrm_t_pose": assert_vrm_t_pose,
                    }),
                    cli.expected_model.as_deref(),
                ),
            )?;
            return print_output(&res, cli.json);
        }
        Commands::Spec { file, quit_after } => {
            let mut raw = load_json_from_path(&file)?;
            if quit_after {
                if let Some(obj) = raw.as_object_mut() {
                    if obj.get("quit_after").is_none() {
                        obj.insert("quit_after".into(), json!(true));
                    }
                }
            }
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = spec::apply_spec(&mut client, raw)?;
            return print_output(&res, cli.json);
        }
        Commands::Raw {
            method,
            params_json,
            file,
        } => {
            let p = if let Some(fp) = file {
                load_json_from_path(&fp)?
            } else {
                load_json_str_or_at_file(&params_json)?
            };
            let mut client = ensure_connected(cli.pid, cli.auto_launch)?;
            let res = client.call(&method, p)?;
            return print_output(&res, cli.json);
        }
    }
}

pub fn run_doctor(target_pid: Option<u32>, auto_launch: bool) -> Result<Value> {
    let local = client::inspect_local_environment();
    let has_running = !find_vroid_pids().is_empty();
    let mut bridge_probe = Value::Null;
    let mut protocol_compatible: Option<bool> = None;
    let mut bridge_error: Option<String> = None;

    if has_running || auto_launch || target_pid.is_some() {
        match ensure_connected(target_pid, auto_launch) {
            Ok(mut c) => {
                protocol_compatible = Some(c.protocol_compatible());
                match c.call("doctor", json!({})) {
                    Ok(mut probe) => {
                        if let Some(obj) = probe.as_object_mut() {
                            obj.insert("bridge_protocol_version".into(), json!(c.bridge_protocol_version));
                            obj.insert("protocol_compatible".into(), json!(c.protocol_compatible()));
                        }
                        bridge_probe = probe;
                    }
                    Err(e) => {
                        bridge_error = Some(e.to_string());
                    }
                }
            }
            Err(e) => {
                bridge_error = Some(e.to_string());
            }
        }
    }

    let local_ok = local.get("vroid_exe").and_then(Value::as_str).is_some()
        && local.get("bridge_dll").and_then(Value::as_str).is_some();
    let probe_ok = bridge_probe.is_null()
        || bridge_probe.get("ok").and_then(Value::as_bool) == Some(true);
    let compat_ok = protocol_compatible.unwrap_or(true);

    Ok(json!({
        "ok": local_ok && probe_ok && compat_ok && bridge_error.is_none(),
        "local": local,
        "bridge": bridge_probe,
        "protocol_compatible": protocol_compatible,
        "bridge_error": bridge_error,
    }))
}

fn offline_clean_recents(
    clear_all: bool,
    pattern: Option<&str>,
    remove_missing: bool,
    remove_temp: bool,
) -> Result<Value> {
    let candidate_dirs = platform::offline_vroid_data_dirs()?;
    let pat_lower = pattern
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let should_remove = |p: &str| -> bool {
        if clear_all {
            return true;
        }
        if remove_missing && !Path::new(p).is_file() {
            return true;
        }
        if remove_temp && vrm_protocol::is_ephemeral_path(p) {
            return true;
        }
        if let Some(ref pat) = pat_lower {
            if p.to_ascii_lowercase().contains(pat) {
                return true;
            }
        }
        false
    };

    let mut removed = Vec::new();
    let mut kept = Vec::new();
    let mut orphan_dirs = 0usize;
    let mut scanned_dirs = Vec::new();

    for vdir in candidate_dirs {
        if !vdir.is_dir() {
            continue;
        }
        scanned_dirs.push(vdir.display().to_string());
        let hp = vdir.join("file_access_history.json");
        if hp.is_file() {
            let txt = std::fs::read_to_string(&hp)?;
            let clean = txt.trim_start_matches('\u{feff}');
            if let Ok(val) = serde_json::from_str::<Value>(clean) {
                if let Some(arr) = val.get("Paths").and_then(|v| v.as_array()) {
                    let mut dir_kept = Vec::new();
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            if should_remove(s) {
                                removed.push(s.to_string());
                            } else {
                                dir_kept.push(s.to_string());
                                kept.push(s.to_string());
                            }
                        }
                    }
                    let out_json = serde_json::to_string(&json!({ "Paths": dir_kept }))?;
                    std::fs::write(&hp, out_json.as_bytes())?;
                }
            }
        }

        let htemp = vdir.join("history_temp");
        if let Ok(rd) = std::fs::read_dir(&htemp) {
            for ent in rd.flatten() {
                if ent.path().is_dir() && std::fs::remove_dir_all(ent.path()).is_ok() {
                    orphan_dirs += 1;
                }
            }
        }
    }

    Ok(json!({
        "ok": true,
        "offline": true,
        "scanned_dirs": scanned_dirs,
        "removed_count": removed.len(),
        "removed_paths": removed,
        "remaining_count": kept.len(),
        "orphan_history_temp_cleaned": orphan_dirs,
    }))
}

