use crate::client::{ensure_connected, find_vroid_pids};
use crate::review::{
    build_comparison_sheet, build_preset_sheet, build_review_sheet, comparison_to_json,
    preset_sheet_to_json, review_to_json, CaptureRenderOpts,
};
use crate::spec;
use anyhow::{anyhow, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

const SERVER_NAME: &str = "vrm-ctl";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const SCULPTING_GUIDE_PROMPT: &str = r#"You are controlling VRoid Studio programmatically via `vrm-ctl` MCP tools.

Recommended Character Creation & Face-Sculpting Workflow:
1. **Initialize or Inspect**:
   - Call `vrm_status`. If VRoid is not open or on the Start Screen, call `vrm_launch` (with `create_variant: "female"` or `"male"`) or `vrm_create_avatar` / `vrm_open`.
   - Note: Temporary/scratch `.vroid` files saved or opened under `Temp/` or `scratch/` automatically avoid polluting VRoid's Start Screen recent-models list (`track_recent: false`). Use `vrm_clean_recents` to prune stale or temporary Start Screen cards.
2. **Macro Structure First (Visual Preset Sheets -> Proportions -> Sliders)**:
   - Use `vrm_preview_presets` to view up to 36 preset thumbnails at once in a single labeled contact sheet PNG (`<0.2s` without modifying the avatar!) before calling `vrm_apply_preset`.
   - Adjust overall head/body proportions (`vrm_set_height`, `vrm_list_params(domain="body")` -> `HeadScale`, `NeckLength`, `ShoulderWidth`).
3. **Fine Face Sculpting (`domain="face"`)**:
   - Every slider exposes a language-independent `key` and `en_label` in addition to its localized `label`. You can search and set sliders by `id`, `key`, `en_label`, or localized `label` regardless of VRoid's UI language.
   - For stylized anime faces beyond UI slider limits, set `allow_overdrive: true` (supports up to +/- 5x slider span).
4. **Colors & Live Custom Textures (Zero Binary Hacking)**:
   - Call `vrm_unlock_textures` (or `vrm_list_textures(unlock=true)`) to initialize editable raster layers AND independent per-category `SharedHairMaterial`s on stock Hair, Clothing, or Accessory presets.
   - Use `vrm_list_colors` + `vrm_set_colors` to set iris, skin, outfit, and per-material hair `Color`, `ShadeColor`, `OutlineColor`, and `EmissionColor` directly in memory.
   - Use `vrm_export_texture` + `vrm_import_texture` to paint custom ombre hair, heterochromia irises, or outfit decals live with full Undo/Redo.
5. **Orthographic Multi-Angle & Reference Overlay Verification**:
   - When matching a 2D character sheet, pass `ortho: true` to `vrm_screenshot` / `vrm_capture_review`, and call `vrm_compare_reference` (`REF | VROID | OVERLAY` with silhouette contour + proportion rulers) to verify exact alignment.
6. **Save & Export**:
   - Save `.vroid` project via `vrm_save` and export `.vrm` (VRM 1.0 or 0.x) via `vrm_export_vrm`."#;

pub fn tool_definitions() -> Value {
    let mut defs = json!([
        {
            "name": "vrm_status",
            "description": "Get VRoid Studio connection status, active screen, model readiness, model_token, protocol compatibility, undo/redo state, current file, and character height in cm. Automatically attaches to a running VRoid Studio if open.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "auto_launch": { "type": "boolean", "description": "Launch VRoid Studio automatically if not running (default false)." }
                }
            }
        },
        {
            "name": "vrm_doctor",
            "description": "Inspect local VRoid Studio environment, bridge library protocol compatibility, running VRoid PIDs, and live in-process IL2CPP symbol health.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "auto_launch": { "type": "boolean", "default": false, "description": "Launch VRoid Studio to run live IL2CPP symbol checks if not already running." }
                }
            }
        },
        {
            "name": "vrm_quit",
            "description": "Quit the exact connected VRoid Studio process. discard=false refuses unsaved changes and never force-terminates; discard=true uses a verified PID fallback if the bridge hangs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "discard": { "type": "boolean", "default": false, "description": "Discard unsaved changes and allow verified process termination fallback." },
                    "grace_ms": { "type": "integer", "minimum": 200, "maximum": 30000, "description": "Optional graceful exit wait window in milliseconds (defaults to 1500 when discard=true, 5000 when discard=false)." }
                }
            }
        },
        {
            "name": "vrm_make_transparent_texture",
            "description": "Replace editable raster layers in one or more texture categories with exact-dimension fully transparent PNGs, with optional verification. By default excludes AdditionalClothingSkinAlphaMask layers when matching by slot name to protect Body skin opacity.",
            "inputSchema": {
                "type": "object",
                "required": ["categories"],
                "properties": {
                    "categories": { "type": "array", "minItems": 1, "items": { "type": "string" } },
                    "unlock": { "type": "boolean", "default": true },
                    "verify": { "type": "boolean", "default": true },
                    "include_skin_masks": { "type": "boolean", "default": false, "description": "Also match AdditionalClothingSkinAlphaMask layers when filtering by slot name (default false)." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_audit_character",
            "description": "Atomically inspect status, height, worn parts, colors, texture alpha metrics, and optional VRM rest-pose + embedded material opacity metadata with assertions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "categories": { "type": "array", "items": { "type": "string" }, "default": ["InnerTop", "InnerBottom", "Body"] },
                    "unlock": { "type": "boolean", "default": false },
                    "include_skin_masks": { "type": "boolean", "default": false },
                    "vrm_path": { "type": "string" },
                    "assert_transparent": { "type": "array", "items": { "type": "string" } },
                    "assert_opaque": { "type": "array", "items": { "type": "string" } },
                    "assert_vrm_opaque": { "type": "array", "items": { "type": "string" }, "description": "VRM embedded material name substrings that must be fully opaque (e.g. ['Body'])." },
                    "expected_skin_hex": { "type": "string" },
                    "skin_channel_tolerance": { "type": "integer", "minimum": 0, "maximum": 255, "default": 0 },
                    "expected_height_cm": { "type": "number" },
                    "height_tolerance_cm": { "type": "number", "default": 0.08 },
                    "assert_vrm_t_pose": { "type": "boolean", "default": false },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_apply_spec",
            "description": "Apply a declarative character JSON object with source, tagged preset actions, single- or multi-domain parameters, height, colors, transparent or custom PNG textures, save/review/export, audit assertions, and optional quit_after.",
            "inputSchema": {
                "type": "object",
                "description": "Character spec object. Supports presets actions apply/apply_preset, clear_preset, or transparent_texture (excluding skin masks by default); params as single domain object, array of domain blocks, or {body, face, ...} map; textures as transparent categories or custom PNG imports ({slot, path}); save_vroid defaults track_recent=false; optional quit_after."
            }
        },
        {
            "name": "vrm_launch",
            "description": "Launch VRoid Studio (if not already running, or spawn an isolated process with new_instance=true), attach the runtime bridge, and optionally create a new female/male base avatar or open a .vroid file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "create_variant": { "type": "string", "enum": ["female", "male"], "description": "Optional: immediately initialize a fresh 'female' (F00) or 'male' (M00) base character." },
                    "open_path": { "type": "string", "description": "Optional: immediately open an existing .vroid file path." },
                    "new_instance": { "type": "boolean", "default": false, "description": "Spawn a separate isolated VRoid Studio instance even if one is already running." }
                }
            }
        },
        {
            "name": "vrm_list_start_models",
            "description": "List character cards on VRoid Studio's Start Screen (recent, sample, old).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "vrm_open_start_model",
            "description": "Open a character card from VRoid Studio's Start Screen by name or index.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Card display name." },
                    "group": { "type": "string", "enum": ["recent", "sample", "old"], "description": "Optional card group disambiguator." },
                    "index": { "type": "integer", "description": "Optional zero-based index within the group." }
                }
            }
        },
        {
            "name": "vrm_create_avatar",
            "description": "Create a new base avatar in VRoid Studio ('female' / F00 or 'male' / M00) and enter Edit mode.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "variant": { "type": "string", "enum": ["female", "male", "F00", "M00"], "default": "female" },
                    "force": { "type": "boolean", "default": true, "description": "If true, closes any currently open model before creating the new avatar." }
                }
            }
        },
        {
            "name": "vrm_open",
            "description": "Open an existing .vroid character file from disk (cleanly closes any open model when force=true).",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Path to .vroid file." },
                    "force": { "type": "boolean", "default": true },
                    "track_recent": { "type": "boolean", "description": "Whether to add this file to VRoid's Start Screen recent list (defaults to false for Temp/scratch paths, true otherwise)." }
                }
            }
        },
        {
            "name": "vrm_save",
            "description": "Save the currently edited character to a .vroid file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Output .vroid file path (optional if model already has a file path)." },
                    "overwrite": { "type": "boolean", "default": true },
                    "track_recent": { "type": "boolean", "description": "Whether to add this file to VRoid's Start Screen recent list (defaults to false for Temp/scratch paths, true otherwise)." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_close",
            "description": "Close the currently open character and return VRoid Studio to the Start Screen.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "force": { "type": "boolean", "default": true }
                }
            }
        },
        {
            "name": "vrm_clean_recents",
            "description": "Clean missing, temporary/scratch, or pattern-matched model entries from VRoid Studio's Start Screen recent-models list and remove orphan history_temp directories.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "clear_all": { "type": "boolean", "default": false },
                    "remove_missing": { "type": "boolean", "default": true },
                    "remove_temp": { "type": "boolean", "default": true },
                    "pattern": { "type": "string", "description": "Optional case-insensitive substring to match paths to remove." }
                }
            }
        },
        {
            "name": "vrm_undo",
            "description": "Undo 1..32 native VRoid editing history steps.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "steps": { "type": "integer", "minimum": 1, "maximum": 32, "default": 1 },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_redo",
            "description": "Redo 1..32 native VRoid editing history steps.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "steps": { "type": "integer", "minimum": 1, "maximum": 32, "default": 1 },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_list_params",
            "description": "List sculpting sliders and parameters in 'face', 'body', 'clothing', 'general' (look/outline/rimlight/toon shading/springbone), or 'expressions'. Supports category and keyword filtering.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "domain": { "type": "string", "enum": ["face", "body", "clothing", "general", "expressions"], "default": "face" },
                    "category": { "type": "string", "description": "Optional category filter (e.g. 'EyeSet', 'Nose', 'MouthInside', 'Eyebrow', 'FaceSkin', 'FaceSet')." },
                    "search": { "type": "string", "description": "Optional case-insensitive keyword filter on id/label (e.g. 'chin', 'iris', 'slant', 'jaw')." },
                    "scope": { "type": "string", "description": "For domain='expressions', optional expression ID filter (e.g. 'Joy', 'Angry', 'Sorrow')." },
                    "unique_only": { "type": "boolean", "default": true, "description": "Deduplicate FaceSet aliases that point to the same underlying slider." },
                    "non_zero_only": { "type": "boolean", "default": false, "description": "Only return sliders whose current value is non-zero." }
                }
            }
        },
        {
            "name": "vrm_set_params",
            "description": "Batch-modify 1..128 sculpting sliders in 'face', 'body', 'clothing', 'general', or 'expressions'. Each item in 'changes' specifies 'id' (or unambiguous label) and numeric/boolean 'value'.",
            "inputSchema": {
                "type": "object",
                "required": ["changes"],
                "properties": {
                    "domain": { "type": "string", "enum": ["face", "body", "clothing", "general", "expressions"], "default": "face" },
                    "changes": {
                        "description": "Array of {id, value} objects or a {id: value} map.",
                        "oneOf": [
                            {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "required": ["id", "value"],
                                    "properties": {
                                        "id": { "type": "string" },
                                        "value": {}
                                    }
                                }
                            },
                            { "type": "object" }
                        ]
                    },
                    "allow_overdrive": { "type": "boolean", "default": false, "description": "Allow values beyond standard UI slider [min, max] bounds for stylized proportions." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_reset_params",
            "description": "Reset sliders in a domain/category (or specific list of ids) back to 0.0.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "domain": { "type": "string", "enum": ["face", "body", "clothing"], "default": "face" },
                    "category": { "type": "string", "description": "Optional category to reset (e.g. 'Nose', 'EyeSet')." },
                    "ids": { "type": "array", "items": { "type": "string" }, "description": "Optional explicit list of parameter ids to reset." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_set_height",
            "description": "Set the character's exact height in centimeters (e.g. 158.0 cm) by solving the body height slider.",
            "inputSchema": {
                "type": "object",
                "required": ["cm"],
                "properties": {
                    "cm": { "type": "number", "minimum": 30, "maximum": 350 },
                    "tolerance_cm": { "type": "number", "default": 0.08 },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_list_presets",
            "description": "Browse presets (with human-readable visual descriptions and closet custom items) for 'face', 'hair', 'clothing', or 'body'.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "area": { "type": "string", "enum": ["face", "hair", "clothing", "body"], "default": "face" },
                    "category": { "type": "string", "description": "Optional category (e.g. Face: EyeSet, Eye, EyeHighlight, EyeWhite, Eyebrow, Eyelash, Eyelid, Eyeline, Nose, Mouth, MouthLine, Lip, Cheek, Skin; Hair: HairSet, HairFront, HairBack, AllHair, HairSideburns, HairTied, HairAhoge; Clothing: Onepiece, Tops, Bottoms, Socks, Shoes, NeckAccessory)." },
                    "search": { "type": "string", "description": "Keyword filter across preset descriptions/labels (e.g. 'sharp', 'droopy', 'bob', 'ponytail', 'pleated')." },
                    "include_custom": { "type": "boolean", "default": false, "description": "Also scan custom closet items in each category." },
                    "offset": { "type": "integer", "default": 0 },
                    "limit": { "type": "integer", "default": 80 }
                }
            }
        },
        {
            "name": "vrm_preview_presets",
            "description": "Render a fast visual contact sheet PNG of 1..36 preset thumbnails (face, hair, clothing, or body) in <0.2s directly from VRoid's asset store without modifying the live character.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "area": { "type": "string", "enum": ["face", "hair", "clothing", "body"], "default": "face" },
                    "category": { "type": "string", "description": "Category filter (e.g. EyeSet, Eye, HairSet, HairFront, HairBack, HairSideburns, Onepiece, Tops, Bottoms, Shoes)." },
                    "search": { "type": "string", "description": "Optional keyword search across preset descriptions." },
                    "indices": { "type": "array", "items": { "type": "integer" }, "description": "Optional list of category indices to cherry-pick." },
                    "include_custom": { "type": "boolean", "default": false },
                    "offset": { "type": "integer", "default": 0 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 36, "default": 20 },
                    "tile_size": { "type": "integer", "minimum": 128, "maximum": 384, "default": 224 },
                    "path": { "type": "string", "description": "Optional file path to save the contact sheet PNG." }
                }
            }
        },
        {
            "name": "vrm_apply_preset",
            "description": "Apply a built-in preset, custom closet item, or clear slot ('<area>/<category>/none') by preset_id or (area, category, index).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "preset_id": { "type": "string", "description": "Preset id returned by vrm_list_presets (e.g. 'face/EyeSet/...' or 'clothing/Tops/none')." },
                    "area": { "type": "string", "enum": ["face", "hair", "clothing", "body"] },
                    "category": { "type": "string" },
                    "index": { "type": "integer" },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_list_colors",
            "description": "List editable color slots (iris, eye highlight, eyebrows, eyelashes, eyeliner, lips, blush/cheeks, skin base/shade/outline, global hair color, clothing colors) with #RRGGBB hex and RGBA values.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "search": { "type": "string", "description": "Optional keyword filter (e.g. 'Iris', 'Hair', 'Lip', 'Skin', 'Cheek', 'Tops')." },
                    "available_only": { "type": "boolean", "default": true },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_set_colors",
            "description": "Modify one or more color slots using hex strings ('#FF6B8A', '#3A7BD5FF') or RGBA float arrays [r, g, b, a].",
            "inputSchema": {
                "type": "object",
                "required": ["changes"],
                "properties": {
                    "changes": {
                        "description": "Array of {id, color} or {id: color} object (e.g. {'colors/Hair/All': '#2B2438', 'colors/Iris/RightEye': '#8EB8E0', 'colors/Iris/LeftEye': '#F5B427'}).",
                        "oneOf": [
                            {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "required": ["id", "color"],
                                    "properties": {
                                        "id": { "type": "string" },
                                        "color": {}
                                    }
                                }
                            },
                            { "type": "object" }
                        ]
                    },
                    "ignore_unavailable": { "type": "boolean", "default": false, "description": "If true, skip color slots that are inactive on the current preset instead of failing." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_list_textures",
            "description": "List editable texture images and raster layers across worn parts (FaceSkin, Iris, Lip, Cheek, FacePaint, HairMaterial, Tops, Dresses, etc.). Pass unlock=true to initialize editable raster layers & independent SharedHairMaterials on stock presets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slot": { "type": "string", "description": "Optional slot filter (e.g. 'FaceSkin', 'Iris', 'Hair', 'HairFront', 'HairBack', 'Lip', 'Tops')." },
                    "unlock": { "type": "boolean", "default": false, "description": "Automatically unlock editable raster layers & SharedHairMaterials on stock presets." },
                    "per_hair_category": { "type": "boolean", "default": true, "description": "Give each worn hair category (HairFront, HairBack, HairSideburns, etc.) its own independent SharedHairMaterial when unlocking." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_unlock_textures",
            "description": "Unlock editable raster layers and per-category SharedHairMaterials on stock Hair, Clothing, or Accessory presets so their textures and material colors (Color, ShadeColor, OutlineColor, EmissionColor) can be edited live.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slot": { "type": "string", "default": "all", "description": "'all', 'hair', 'clothing', 'accessory', or specific category like 'HairBack', 'Tops'." },
                    "per_hair_category": { "type": "boolean", "default": true },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_export_texture",
            "description": "Export a raster texture layer from the current character to a PNG file on disk. Identify the layer either by 'slot' (e.g. 'Iris', 'Eyeline', 'EyeHighlight', 'InnerTop') or explicit ('transferable_id', 'image_id').",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "slot": { "type": "string", "description": "Texture slot name (e.g. 'Iris', 'Eyeline', 'EyeHighlight', 'InnerTop') to auto-resolve IDs (excludes AdditionalClothingSkinAlphaMask by default)." },
                    "unlock": { "type": "boolean", "default": false, "description": "Unlock stock raster layers before resolving 'slot'." },
                    "include_skin_masks": { "type": "boolean", "default": false },
                    "transferable_id": { "type": "string" },
                    "image_id": { "type": "string" },
                    "node_id": { "type": "string", "description": "Optional specific layer node_id (defaults to first layer)." },
                    "path": { "type": "string", "description": "Output PNG file path." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_import_texture",
            "description": "Import a PNG image from disk onto an existing raster layer (or as a new top layer with add_layer=true), identified either by 'slot' (e.g. 'Iris', 'Eyeline', 'EyeHighlight') or explicit ('transferable_id', 'image_id'), with full Undo/Redo support.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "slot": { "type": "string", "description": "Texture slot name (e.g. 'Iris', 'Eyeline', 'EyeHighlight', 'InnerTop') to auto-resolve IDs (excludes AdditionalClothingSkinAlphaMask by default)." },
                    "unlock": { "type": "boolean", "default": false, "description": "Unlock stock raster layers before resolving 'slot'." },
                    "include_skin_masks": { "type": "boolean", "default": false },
                    "add_layer": { "type": "boolean", "default": false, "description": "Add as a new top raster layer instead of replacing the existing first layer." },
                    "transferable_id": { "type": "string" },
                    "image_id": { "type": "string" },
                    "node_id": { "type": "string", "description": "Optional existing layer node_id to replace." },
                    "path": { "type": "string", "description": "Input PNG file path." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_hair",
            "description": "Inspect or edit hair groups, materials, guide transforms (position/scale/rotation), procedural parameters, and spring physics bones in a hair category (HairFront, HairBack, AllHair, HairSideburns, HairTied, HairAhoge, HairHanege).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["list_groups", "add_procedural", "remove_group", "set_group_params", "create_material", "duplicate_material", "list_bones", "generate_bones"], "default": "list_groups" },
                    "category": { "type": "string", "default": "HairFront" },
                    "node_id": { "type": "string", "description": "Hair group node_id (pass in list_groups to inspect detailed parameters, or in remove_group/set_group_params/duplicate_material)." },
                    "name": { "type": "string" },
                    "visible": { "type": "boolean" },
                    "color": { "description": "Optional group color (#RRGGBB or [r,g,b,a])." },
                    "position": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "scale": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "rotation": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 },
                    "changes": { "type": "object", "description": "Procedural hair parameter overrides keyed by 'groupIdx/paramIdx' or parameter label." },
                    "bone_count": { "type": "integer", "description": "For generate_bones: target bone group count (1..100)." },
                    "bone_edge": { "type": "number", "description": "For generate_bones: grouping threshold (0.0..1.0)." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_accessory",
            "description": "List accessory templates (glasses, cat/fox/rabbit ears, tails, hats, wings, headphones) and worn instances, or add/remove/duplicate/configure an accessory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "add", "remove", "duplicate", "configure"], "default": "list" },
                    "include_templates": { "type": "boolean", "default": true },
                    "template_id": { "type": "string", "description": "Required when action='add'." },
                    "instance_id": { "type": "string", "description": "Required when action='remove', 'duplicate', or 'configure'." },
                    "visible": { "type": "boolean" },
                    "bone_index": { "type": "integer" },
                    "position": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "scale": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "rotation": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 },
                    "shape": { "type": "object", "description": "Map of shape slider index/label -> float value." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_expression_and_camera",
            "description": "List/preview facial expressions on the character (Joy, Angry, Sorrow, Surprised, Fun, Close, or 'reset') and/or frame VRoid Studio's live 3D viewport camera.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list_expressions": { "type": "boolean", "default": false },
                    "expression": { "type": "string", "description": "Expression id to preview (e.g. 'Joy', 'Angry', 'Sorrow', 'Surprised', 'Fun', 'Close', or 'reset' to clear)." },
                    "camera_region": { "type": "string", "enum": ["face", "head", "upper", "body", "legs", "feet", "reset"], "description": "Optional live viewport camera framing region." },
                    "camera_angle": { "type": "string", "enum": ["front", "3q_right", "3q_left", "right", "left", "back"], "default": "front" },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_screenshot",
            "description": "Capture a clean PNG render of the character from a deterministic camera angle ('front', 'three_quarter', 'three_quarter_left', 'side', 'side_left', 'back', 'upper_*', 'full_*', 'viewport', or 'ui'). Supports orthographic projection, custom FOV, zoom, and transparent alpha.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "view": { "type": "string", "default": "front" },
                    "size": { "type": "integer", "minimum": 256, "maximum": 2048, "default": 768 },
                    "ortho": { "type": "boolean", "default": false, "description": "Orthographic projection (zero perspective distortion, ideal for matching 2D character turnaround art)." },
                    "fov": { "type": "number", "minimum": 4, "maximum": 90, "default": 24 },
                    "yaw": { "type": "number", "minimum": -180, "maximum": 180 },
                    "pitch": { "type": "number", "minimum": -75, "maximum": 75 },
                    "zoom": { "type": "number", "minimum": 0.25, "maximum": 5.0, "default": 1.0 },
                    "y_offset": { "type": "number", "default": 0.0 },
                    "transparent": { "type": "boolean", "default": false },
                    "path": { "type": "string", "description": "Optional file path to also save the PNG on disk." },
                    "expected_model": { "type": "string" }
                }
            }
        },
        {
            "name": "vrm_capture_review",
            "description": "Render a multi-angle turnaround contact sheet (default 2x2 grid: front, three_quarter, side, full_front) into a single labeled PNG image for visual 3D inspection.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "views": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "1..6 views (defaults to ['front', 'three_quarter', 'side', 'full_front'])."
                    },
                    "tile_size": { "type": "integer", "minimum": 256, "maximum": 1024, "default": 512 },
                    "ortho": { "type": "boolean", "default": false },
                    "fov": { "type": "number", "minimum": 4, "maximum": 90 },
                    "zoom": { "type": "number", "minimum": 0.25, "maximum": 5.0 },
                    "y_offset": { "type": "number" },
                    "path": { "type": "string", "description": "Optional file path to save the stitched PNG contact sheet." }
                }
            }
        },
        {
            "name": "vrm_compare_reference",
            "description": "Build a 3-panel `REF | VROID | OVERLAY` visual alignment and silhouette comparison sheet against a PNG or JPEG reference image (with optional [x,y,w,h] crop, orthographic projection, cyan silhouette contour, and 10%/25%/50%/75%/90% proportion ruler lines).",
            "inputSchema": {
                "type": "object",
                "required": ["reference_path"],
                "properties": {
                    "reference_path": { "type": "string", "description": "Path to reference PNG or JPEG image." },
                    "crop": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4, "description": "Optional [x, y, width, height] crop rectangle in reference image pixels." },
                    "view": { "type": "string", "default": "full_front", "description": "VRoid view to render (e.g. 'front', 'side', 'full_front', 'full_side', 'upper_front')." },
                    "tile_size": { "type": "integer", "minimum": 256, "maximum": 1024, "default": 640 },
                    "ortho": { "type": "boolean", "default": true, "description": "Use orthographic projection (default true to match 2D turnaround sheets)." },
                    "fov": { "type": "number", "minimum": 4, "maximum": 90 },
                    "zoom": { "type": "number", "minimum": 0.25, "maximum": 5.0 },
                    "y_offset": { "type": "number" },
                    "path": { "type": "string", "description": "Optional output PNG file path." }
                }
            }
        },
        {
            "name": "vrm_export_vrm",
            "description": "Export the current character to a .vrm file (VRM 1.0 by default, or VRM 0.x with version=0) using VRoid Studio's native VRM exporter.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Output .vrm file path." },
                    "version": { "type": "integer", "enum": [0, 1], "default": 1, "description": "1 for VRM 1.0, 0 for VRM 0.x." },
                    "title": { "type": "string", "description": "Avatar title/name in VRM metadata (defaults to 'VRoid Character' if unset)." },
                    "author": { "type": "string", "description": "Author name in VRM metadata (defaults to 'vrm-ctl' if unset)." },
                    "hair_combination": { "type": "boolean", "description": "Combine hair meshes." },
                    "shrink_texture": { "type": "boolean", "default": false },
                    "mesh_optimization": { "type": "boolean", "default": false },
                    "overwrite": { "type": "boolean", "default": true },
                    "expected_model": { "type": "string" }
                }
            }
        }
    ]);
    if let Some(arr) = defs.as_array_mut() {
        for tool in arr {
            if let Some(schema) = tool.get_mut("inputSchema").and_then(Value::as_object_mut) {
                let props = schema
                    .entry("properties".to_string())
                    .or_insert_with(|| json!({}));
                if let Some(pmap) = props.as_object_mut() {
                    pmap.entry("pid".to_string()).or_insert_with(|| {
                        json!({
                            "type": "integer",
                            "description": "Optional target VRoid Studio PID for multi-instance isolation."
                        })
                    });
                }
            }
        }
    }
    defs
}

fn execute_mcp_tool(name: &str, args: &Value, default_auto_launch: bool) -> Result<Value> {
    let pid = args.get("pid").and_then(Value::as_u64).map(|n| n as u32);
    match name {
        "vrm_status" => {
            let auto_launch = args
                .get("auto_launch")
                .and_then(|v| v.as_bool())
                .unwrap_or(default_auto_launch);
            let running_pids = find_vroid_pids();
            if !auto_launch && pid.is_none() && running_pids.is_empty() {
                return Ok(text_result(json!({
                    "running": false,
                    "connected": false,
                    "platform": std::env::consts::OS,
                    "cli_version": SERVER_VERSION,
                    "cli_protocol_version": vrm_protocol::PROTOCOL_VERSION,
                    "hint": "VRoid Studio is not running. Call vrm_launch to start it."
                })));
            }
            if !auto_launch && pid.is_none() {
                if let Some(report) = crate::client::unbridged_running_status_report(&running_pids) {
                    return Ok(text_result(report));
                }
            }
            let mut client = ensure_connected(pid, auto_launch)?;
            let mut st = client.call("status", json!({}))?;
            if let Some(obj) = st.as_object_mut() {
                obj.insert("cli_protocol_version".into(), json!(vrm_protocol::PROTOCOL_VERSION));
                obj.insert("bridge_protocol_version".into(), json!(client.bridge_protocol_version));
                obj.insert("protocol_compatible".into(), json!(client.protocol_compatible()));
            }
            Ok(text_result(st))
        }
        "vrm_doctor" => {
            let auto_launch = args
                .get("auto_launch")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(text_result(crate::run_doctor(pid, auto_launch)?))
        }
        "vrm_quit" => {
            let discard = args
                .get("discard")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let client = ensure_connected(pid, false)?;
            let res = if let Some(ms) = args.get("grace_ms").and_then(Value::as_u64) {
                client.quit_with_fallback_grace(
                    discard,
                    std::time::Duration::from_millis(ms.clamp(200, 30_000)),
                )?
            } else {
                client.quit_with_fallback(discard)?
            };
            Ok(text_result(res))
        }
        "vrm_make_transparent_texture" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(spec::make_transparent_texture(
                &mut client,
                args.clone(),
            )?))
        }
        "vrm_audit_character" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(spec::audit_character(
                &mut client,
                args.clone(),
            )?))
        }
        "vrm_apply_spec" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(spec::apply_spec(&mut client, args.clone())?))
        }
        "vrm_launch" => {
            let new_instance = args
                .get("new_instance")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let target_pid = if new_instance {
                Some(crate::client::launch_vroid_process(None)?)
            } else {
                pid
            };
            let mut client = ensure_connected(target_pid, true)?;
            let mut st = client.call("status", json!({}))?;
            if let Some(var) = args.get("create_variant").and_then(|v| v.as_str()) {
                st = client.call("create_avatar", json!({ "variant": var, "force": true }))?;
            } else if let Some(op) = args.get("open_path").and_then(|v| v.as_str()) {
                st = client.call("open_vroid", json!({ "path": op, "force": true }))?;
            }
            if let Some(obj) = st.as_object_mut() {
                obj.insert("pid".into(), json!(client.pid));
                obj.insert("protocol_compatible".into(), json!(client.protocol_compatible()));
            }
            Ok(text_result(st))
        }
        "vrm_list_start_models" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("list_start_models", json!({}))?))
        }
        "vrm_open_start_model" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("open_start_model", args.clone())?))
        }
        "vrm_create_avatar" => {
            let mut client = ensure_connected(pid, true)?;
            Ok(text_result(client.call("create_avatar", args.clone())?))
        }
        "vrm_open" => {
            let mut client = ensure_connected(pid, true)?;
            Ok(text_result(client.call("open_vroid", args.clone())?))
        }
        "vrm_save" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("save_vroid", args.clone())?))
        }
        "vrm_close" => {
            let mut client = ensure_connected(pid, false)?;
            Ok(text_result(client.call("close_model", args.clone())?))
        }
        "vrm_clean_recents" => {
            if !find_vroid_pids().is_empty() {
                let mut client = ensure_connected(pid, false)?;
                Ok(text_result(client.call("clean_recents", args.clone())?))
            } else {
                let clear_all = args
                    .get("clear_all")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let remove_missing = args
                    .get("remove_missing")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let remove_temp = args
                    .get("remove_temp")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let pattern = args.get("pattern").and_then(|v| v.as_str());
                Ok(text_result(crate::offline_clean_recents(
                    clear_all,
                    pattern,
                    remove_missing,
                    remove_temp,
                )?))
            }
        }
        "vrm_undo" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("undo", args.clone())?))
        }
        "vrm_redo" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("redo", args.clone())?))
        }
        "vrm_list_params" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("list_params", args.clone())?))
        }
        "vrm_set_params" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("set_params", args.clone())?))
        }
        "vrm_reset_params" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("reset_params", args.clone())?))
        }
        "vrm_set_height" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("set_height", args.clone())?))
        }
        "vrm_list_presets" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("list_presets", args.clone())?))
        }
        "vrm_preview_presets" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            let tile_size = args
                .get("tile_size")
                .and_then(|v| v.as_u64())
                .unwrap_or(224) as u32;
            let out_path = args.get("path").and_then(|v| v.as_str()).map(Path::new);
            let sheet = build_preset_sheet(&mut client, args.clone(), tile_size, out_path)?;
            let meta = preset_sheet_to_json(&sheet, out_path);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&sheet.png_bytes);
            Ok(json!({
                "content": [
                    {
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/png"
                    },
                    {
                        "type": "text",
                        "text": serde_json::to_string_pretty(&meta)?
                    }
                ]
            }))
        }
        "vrm_apply_preset" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("apply_preset", args.clone())?))
        }
        "vrm_list_colors" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("list_colors", args.clone())?))
        }
        "vrm_set_colors" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("set_colors", args.clone())?))
        }
        "vrm_list_textures" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("list_textures", args.clone())?))
        }
        "vrm_unlock_textures" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("unlock_textures", args.clone())?))
        }
        "vrm_export_texture" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(spec::export_texture_slot(
                &mut client,
                args.clone(),
            )?))
        }
        "vrm_import_texture" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(spec::import_texture_slot(
                &mut client,
                args.clone(),
            )?))
        }
        "vrm_hair" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            let op = args
                .get("op")
                .and_then(|v| v.as_str())
                .unwrap_or("list_groups");
            let res = match op {
                "list_groups" => client.call("list_hair_groups", args.clone())?,
                "add_procedural" => {
                    let mut p = args.clone();
                    p["action"] = json!("add_procedural");
                    client.call("edit_hair", p)?
                }
                "remove_group" => {
                    let mut p = args.clone();
                    p["action"] = json!("remove");
                    client.call("edit_hair", p)?
                }
                "set_group_params" => {
                    let mut p = args.clone();
                    p["action"] = json!("set_params");
                    client.call("edit_hair", p)?
                }
                "create_material" => {
                    let mut p = args.clone();
                    p["action"] = json!("create_material");
                    client.call("edit_hair", p)?
                }
                "duplicate_material" => {
                    let mut p = args.clone();
                    p["action"] = json!("duplicate_material");
                    client.call("edit_hair", p)?
                }
                "list_bones" => client.call("list_hair_bones", args.clone())?,
                "generate_bones" => {
                    let mut p = json!({
                        "category": args.get("category").cloned().unwrap_or(json!("HairFront")),
                    });
                    if let Some(c) = args.get("bone_count") {
                        p["count"] = c.clone();
                    }
                    if let Some(e) = args.get("bone_edge") {
                        p["edge"] = e.clone();
                    }
                    if let Some(token) = args.get("expected_model") {
                        p["expected_model"] = token.clone();
                    }
                    client.call("generate_hair_bones", p)?
                }
                other => return Err(anyhow!("Unknown vrm_hair op '{other}'")),
            };
            Ok(text_result(res))
        }
        "vrm_accessory" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list");
            let res = if action == "list" {
                client.call("list_accessories", args.clone())?
            } else {
                client.call("edit_accessory", args.clone())?
            };
            Ok(text_result(res))
        }
        "vrm_expression_and_camera" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            let mut out = json!({});
            if args
                .get("list_expressions")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                out["expressions"] = client.call("list_expressions", json!({}))?;
            }
            if let Some(expr) = args.get("expression") {
                let mut request = json!({ "expression": expr });
                if let Some(token) = args.get("expected_model") {
                    request["expected_model"] = token.clone();
                }
                out["expression_result"] = client.call("preview_expression", request)?;
            }
            if let Some(reg) = args.get("camera_region") {
                let ang = args
                    .get("camera_angle")
                    .cloned()
                    .unwrap_or_else(|| json!("front"));
                out["camera_result"] =
                    client.call("camera", json!({ "region": reg, "angle": ang }))?;
            }
            Ok(text_result(out))
        }
        "vrm_screenshot" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            let mut req = args.clone();
            req["return_base64"] = json!(true);
            let mut res = client.call("screenshot", req)?;
            let b64 = res
                .get("base64")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(obj) = res.as_object_mut() {
                obj.remove("base64");
            }
            Ok(json!({
                "content": [
                    {
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/png"
                    },
                    {
                        "type": "text",
                        "text": serde_json::to_string_pretty(&res)?
                    }
                ]
            }))
        }
        "vrm_capture_review" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            let views: Vec<String> = args
                .get("views")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let tile_size = args
                .get("tile_size")
                .and_then(|v| v.as_u64())
                .unwrap_or(512) as u32;
            let opts = CaptureRenderOpts {
                ortho: args.get("ortho").and_then(|v| v.as_bool()).unwrap_or(false),
                fov: args.get("fov").and_then(|v| v.as_f64()).map(|n| n as f32),
                zoom: args.get("zoom").and_then(|v| v.as_f64()).map(|n| n as f32),
                y_offset: args
                    .get("y_offset")
                    .and_then(|v| v.as_f64())
                    .map(|n| n as f32),
                transparent: false,
            };
            let out_path = args.get("path").and_then(|v| v.as_str()).map(Path::new);
            let sheet = build_review_sheet(&mut client, &views, tile_size, &opts, out_path)?;
            let meta = review_to_json(&sheet, out_path, false);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&sheet.png_bytes);
            Ok(json!({
                "content": [
                    {
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/png"
                    },
                    {
                        "type": "text",
                        "text": serde_json::to_string_pretty(&meta)?
                    }
                ]
            }))
        }
        "vrm_compare_reference" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            let ref_path_str = args
                .get("reference_path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing 'reference_path'"))?;
            let crop: Option<[u32; 4]> =
                args.get("crop").and_then(|v| v.as_array()).and_then(|arr| {
                    if arr.len() == 4 {
                        Some([
                            arr[0].as_u64()? as u32,
                            arr[1].as_u64()? as u32,
                            arr[2].as_u64()? as u32,
                            arr[3].as_u64()? as u32,
                        ])
                    } else {
                        None
                    }
                });
            let view = args
                .get("view")
                .and_then(|v| v.as_str())
                .unwrap_or("full_front");
            let tile_size = args
                .get("tile_size")
                .and_then(|v| v.as_u64())
                .unwrap_or(640) as u32;
            let opts = CaptureRenderOpts {
                ortho: args.get("ortho").and_then(|v| v.as_bool()).unwrap_or(true),
                fov: args.get("fov").and_then(|v| v.as_f64()).map(|n| n as f32),
                zoom: args.get("zoom").and_then(|v| v.as_f64()).map(|n| n as f32),
                y_offset: args
                    .get("y_offset")
                    .and_then(|v| v.as_f64())
                    .map(|n| n as f32),
                transparent: true,
            };
            let out_path = args.get("path").and_then(|v| v.as_str()).map(Path::new);
            let sheet = build_comparison_sheet(
                &mut client,
                Path::new(ref_path_str),
                crop,
                view,
                tile_size,
                &opts,
                out_path,
            )?;
            let meta = comparison_to_json(&sheet, out_path);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&sheet.png_bytes);
            Ok(json!({
                "content": [
                    {
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/png"
                    },
                    {
                        "type": "text",
                        "text": serde_json::to_string_pretty(&meta)?
                    }
                ]
            }))
        }
        "vrm_export_vrm" => {
            let mut client = ensure_connected(pid, default_auto_launch)?;
            Ok(text_result(client.call("export_vrm", args.clone())?))
        }
        other => Err(anyhow!("Unknown MCP tool '{other}'")),
    }
}

fn text_result(val: Value) -> Value {
    let txt = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
    json!({
        "content": [
            {
                "type": "text",
                "text": txt
            }
        ]
    })
}

fn handle_jsonrpc(msg: Value, default_auto_launch: bool) -> Option<Value> {
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id = msg.get("id").cloned();

    // Notifications have no id -> no response
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let req_id = id.unwrap();
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            let negotiated = match client_ver {
                "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
                _ => "2024-11-05",
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "prompts": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION
                    },
                    "instructions": SCULPTING_GUIDE_PROMPT
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": tool_definitions()
            }
        })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let tool_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match execute_mcp_tool(tool_name, &tool_args, default_auto_launch) {
                Ok(res) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": res
                })),
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "isError": true,
                        "content": [
                            {
                                "type": "text",
                                "text": format!("Error: {err:#}")
                            }
                        ]
                    }
                })),
            }
        }
        "prompts/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "prompts": [
                    {
                        "name": "vrm_face_sculpting_guide",
                        "description": "Best-practice workflow for creating and sculpting anime faces/characters in VRoid Studio with visual multi-angle verification."
                    }
                ]
            }
        })),
        "prompts/get" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "description": "VRoid Studio Character Artist & Face Sculpting Guide",
                "messages": [
                    {
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": SCULPTING_GUIDE_PROMPT
                        }
                    }
                ]
            }
        })),
        "resources/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "resources": [] }
        })),
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}")
            }
        })),
    }
}

pub fn run_mcp_stdio(default_auto_launch: bool) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

    loop {
        let mut first_line = String::new();
        let n = reader.read_line(&mut first_line)?;
        if n == 0 {
            break; // EOF
        }
        let trimmed = first_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Support both newline-delimited JSON-RPC (MCP standard) and Content-Length framed JSON-RPC
        let (use_content_length, payload_str) =
            if trimmed.to_ascii_lowercase().starts_with("content-length:") {
                let len_str = trimmed.split(':').nth(1).unwrap_or("0").trim();
                let content_len: usize = len_str.parse().unwrap_or(0);
                // Consume remaining headers until blank line
                loop {
                    let mut hdr_line = String::new();
                    let hn = reader.read_line(&mut hdr_line)?;
                    if hn == 0 || hdr_line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0u8; content_len];
                reader.read_exact(&mut body)?;
                (true, String::from_utf8_lossy(&body).into_owned())
            } else {
                (false, trimmed.to_string())
            };

        let parsed: Value = match serde_json::from_str(&payload_str) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                write_mcp_message(&mut writer, &err_resp, use_content_length)?;
                continue;
            }
        };

        if let Some(arr) = parsed.as_array() {
            let mut responses = Vec::new();
            for item in arr {
                if let Some(r) = handle_jsonrpc(item.clone(), default_auto_launch) {
                    responses.push(r);
                }
            }
            if !responses.is_empty() {
                write_mcp_message(&mut writer, &Value::Array(responses), use_content_length)?;
            }
        } else if let Some(resp) = handle_jsonrpc(parsed, default_auto_launch) {
            write_mcp_message(&mut writer, &resp, use_content_length)?;
        }
    }
    Ok(())
}

fn write_mcp_message(writer: &mut impl Write, msg: &Value, use_content_length: bool) -> Result<()> {
    let s = serde_json::to_string(msg)?;
    if use_content_length {
        write!(writer, "Content-Length: {}\r\n\r\n{}", s.len(), s)?;
    } else {
        writeln!(writer, "{s}")?;
    }
    writer.flush()?;
    Ok(())
}
