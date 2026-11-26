use anyhow::{anyhow, bail, Result};
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "vrm-ctl",
    version,
    about = "Control VRoid Studio programmatically via CLI or MCP Server (face sculpting, presets, colors, textures, camera, comparison, VRM export)"
)]
pub struct Cli {
    /// Output machine-readable JSON
    #[arg(long, global = true)]
    pub json: bool,

    /// Write pretty UTF-8 (no BOM) JSON output directly to a file (avoids PowerShell UTF-16LE redirection)
    #[arg(long, global = true)]
    pub out_json: Option<PathBuf>,

    /// Automatically launch VRoid Studio if it is not running
    #[arg(long, global = true)]
    pub auto_launch: bool,

    /// Target a specific VRoidStudio.exe PID
    #[arg(long, global = true)]
    pub pid: Option<u32>,

    /// Require mutating RPCs to target this model token
    #[arg(long, global = true)]
    pub expected_model: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Start the Model Context Protocol (MCP) server over stdio
    Mcp {
        /// Auto-launch VRoid Studio on first tool call if not running
        #[arg(long)]
        auto_launch: bool,
    },

    /// Inspect VRoid Studio process, bridge status, active model, and height
    Status,

    /// Check local environment, bridge protocol compatibility, and live VRoid IL2CPP symbols
    Doctor,

    /// Launch VRoid Studio (if not running), attach bridge, and optionally initialize or open a model
    Launch {
        /// Optional: create a new avatar immediately ('female' or 'male')
        #[arg(long)]
        create: Option<String>,
        /// Optional: open an existing .vroid file immediately
        #[arg(long)]
        open: Option<PathBuf>,
        /// Force launching a separate new VRoidStudio.exe process even if one is already running
        #[arg(long)]
        new_instance: bool,
    },

    /// List recent, sample, and legacy models on VRoid's Start Screen
    StartModels,

    /// Open a model card from VRoid's Start Screen
    OpenStartModel {
        /// Card display name
        #[arg(long)]
        name: Option<String>,
        /// Card group ('recent', 'sample', 'old')
        #[arg(long)]
        group: Option<String>,
        /// Zero-based index within group
        #[arg(long)]
        index: Option<usize>,
        /// Close any currently open model before opening this card
        #[arg(long)]
        force: bool,
    },

    /// Clean temporary, missing, or unwanted model entries from VRoid's Start Screen & history_temp
    CleanRecents {
        /// Clear ALL entries from VRoid's recent-models list
        #[arg(long)]
        all: bool,
        /// Optional case-insensitive substring filter on path/name to remove
        #[arg(short, long)]
        pattern: Option<String>,
        /// Keep entries whose .vroid file no longer exists on disk
        #[arg(long)]
        keep_missing: bool,
        /// Keep entries located in Temp / scratch / staging directories
        #[arg(long)]
        keep_temp: bool,
    },

    /// Create a new base character ('female' / F00 or 'male' / M00)
    #[command(alias = "create-avatar")]
    Create {
        /// Base template variant: 'female' (F00) or 'male' (M00)
        #[arg(default_value = "female")]
        variant: String,
        /// Do not close an already-open character
        #[arg(long)]
        no_force: bool,
    },

    /// Open an existing .vroid file from disk
    #[command(alias = "open-vroid")]
    Open {
        /// Path to .vroid file
        path: PathBuf,
        #[arg(long)]
        no_force: bool,
        /// Do not add this file to VRoid's Start Screen recent-models list
        #[arg(long, alias = "no-track-recent")]
        ephemeral: bool,
        /// Explicitly add this file to VRoid's recent-models list even if under Temp/
        #[arg(long)]
        track_recent: bool,
    },

    /// Save the current character to a .vroid file
    #[command(alias = "save-vroid")]
    Save {
        /// Output .vroid file path (optional if model already has a path)
        path: Option<PathBuf>,
        /// Refuse overwriting an existing file
        #[arg(long)]
        no_overwrite: bool,
        /// Do not add this file to VRoid's Start Screen recent-models list
        #[arg(long, alias = "no-track-recent")]
        ephemeral: bool,
        /// Explicitly add this file to VRoid's recent-models list even if under Temp/
        #[arg(long)]
        track_recent: bool,
    },

    /// Close the currently open model and return to VRoid's Start Screen
    Close {
        #[arg(long)]
        no_force: bool,
    },

    /// Undo 1..32 native VRoid history steps
    Undo {
        #[arg(default_value_t = 1)]
        steps: u32,
    },

    /// Redo 1..32 native VRoid history steps
    Redo {
        #[arg(default_value_t = 1)]
        steps: u32,
    },

    /// Quit VRoid Studio cleanly
    Quit {
        /// Discard unsaved changes without dialog
        #[arg(long)]
        discard: bool,
        /// Graceful exit wait window in milliseconds before discard fallback (200..30000; default 1500 with --discard, 5000 without)
        #[arg(long)]
        grace_ms: Option<u64>,
    },

    /// List sculpting sliders & parameters (face, body, clothing, general, expressions)
    Params {
        /// Parameter domain: face, body, clothing, general, expressions (positional or via --domain)
        domain: Option<String>,
        /// Parameter domain flag (equivalent to positional DOMAIN; defaults to 'face')
        #[arg(short = 'd', long = "domain")]
        domain_flag: Option<String>,
        /// Filter by category (e.g. EyeSet, Nose, MouthInside, Eyebrow, FaceSkin)
        #[arg(short, long)]
        category: Option<String>,
        /// Case-insensitive keyword search across id, key, en_label, and localized label
        #[arg(short, long)]
        search: Option<String>,
        /// Expression scope when domain='expressions' (e.g. Joy, Angry)
        #[arg(long)]
        scope: Option<String>,
        /// Include duplicate FaceSet alias entries
        #[arg(long)]
        all_aliases: bool,
        /// Only show non-zero sliders
        #[arg(long)]
        non_zero: bool,
    },

    /// Batch-set sliders using KEY=VALUE pairs or `--file changes.json` (PowerShell-safe)
    Set {
        /// Parameter domain: face, body, clothing, general, expressions
        #[arg(short, long, default_value = "face")]
        domain: String,
        /// Allow slider overdrive beyond standard UI [min, max] limits (up to +/- 5x span)
        #[arg(long)]
        overdrive: bool,
        /// Read JSON array/object of changes from a file path (UTF-8 BOM safe) or '-' for stdin
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Optional JSON array/object of changes (or `@path.json`) instead of KEY=VALUE args
        #[arg(long)]
        changes_json: Option<String>,
        /// One or more `ID_OR_KEY_OR_LABEL=VALUE` assignments
        assignments: Vec<String>,
    },

    /// Reset sliders in a domain or category back to default 0.0
    Reset {
        #[arg(short, long, default_value = "face")]
        domain: String,
        #[arg(short, long)]
        category: Option<String>,
        /// Optional explicit parameter IDs to reset
        ids: Vec<String>,
    },

    /// Get or set exact character height in centimeters
    Height {
        /// Target height in centimeters (omit to read current height)
        cm: Option<f32>,
        /// Stop refining once the measured height is within this tolerance
        #[arg(long, default_value_t = 0.08)]
        tolerance_cm: f32,
    },

    /// List presets in face, hair, clothing, or body (with human-readable visual labels)
    Presets {
        /// Preset area: face, hair, clothing, body (positional or via --area)
        area: Option<String>,
        /// Preset area flag (equivalent to positional AREA; defaults to 'face')
        #[arg(short = 'a', long = "area")]
        area_flag: Option<String>,
        /// Filter by category (e.g. EyeSet, Eye, HairSet, HairFront, Onepiece, Tops)
        #[arg(short, long)]
        category: Option<String>,
        /// Keyword search across preset descriptions (e.g. sharp, bob, ponytail, skirt)
        #[arg(short, long)]
        search: Option<String>,
        /// Include closet custom items
        #[arg(long)]
        custom: bool,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },

    /// Render a fast visual thumbnail contact sheet of presets (1..36 per sheet, <0.2s without modifying the avatar)
    PresetSheet {
        /// Preset area: face, hair, clothing, body (positional or via --area)
        area: Option<String>,
        /// Preset area flag (equivalent to positional AREA; defaults to 'face')
        #[arg(short = 'a', long = "area")]
        area_flag: Option<String>,
        /// Filter by category (e.g. EyeSet, Eye, HairSet, HairFront, HairSideburns, Onepiece, Tops)
        #[arg(short, long)]
        category: Option<String>,
        /// Keyword search across preset descriptions
        #[arg(short, long)]
        search: Option<String>,
        /// Optional comma-separated category indices to cherry-pick (e.g. `1,5,12,15`)
        #[arg(long, value_delimiter = ',')]
        indices: Vec<usize>,
        /// Include closet custom items
        #[arg(long)]
        custom: bool,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Per-thumbnail tile size in pixels (128..384)
        #[arg(long, default_value_t = 224)]
        tile_size: u32,
        /// Output PNG file path
        #[arg(short, long, default_value = "preset_sheet.png")]
        out: PathBuf,
    },

    /// Apply a preset by ID (e.g. `face/EyeSet/...` or `clothing/Tops/none`) or `--area --category --index`
    ApplyPreset {
        /// Preset ID from `presets` command
        preset_id: Option<String>,
        #[arg(long)]
        area: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        index: Option<usize>,
    },

    /// List worn transferable parts or import a .vroidcustomitem
    Parts {
        /// Optional path to a .vroidcustomitem file to import
        #[arg(long)]
        import: Option<PathBuf>,
        /// Save modified worn items to custom closet
        #[arg(long)]
        save_custom: bool,
    },

    /// List editable color slots (iris, skin, hair, HairMaterial shade/outline/emission, makeup, outfit)
    Colors {
        /// Optional keyword filter (e.g. Iris, Hair, HairMaterial, Lip, Cheek, Skin)
        #[arg(short, long)]
        search: Option<String>,
        /// Include currently inactive slots
        #[arg(long)]
        all: bool,
    },

    /// Set one or more color slots via `ID=#RRGGBB` pairs or `--file colors.json`
    SetColor {
        /// Optional JSON file of color changes (`{id: "#HEX"}` or `[{id, color}]`)
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Skip color slots that are inactive on the current preset instead of failing
        #[arg(long)]
        ignore_unavailable: bool,
        /// One or more `COLOR_ID=#HEX` assignments
        assignments: Vec<String>,
    },

    /// List editable texture images & raster layers across worn parts
    Textures {
        /// Optional slot filter (e.g. FaceSkin, Iris, Hair, HairFront, HairBack, Lip, Tops)
        #[arg(short, long)]
        slot: Option<String>,
        /// Automatically unlock editable raster layers & SharedHairMaterials on stock presets
        #[arg(short, long)]
        unlock: bool,
        /// Keep a single shared hair material instead of splitting per hair category when unlocking
        #[arg(long)]
        shared_hair: bool,
    },

    /// Unlock editable raster layers & independent SharedHairMaterials on stock Hair, Clothing, or Accessory presets
    UnlockTextures {
        /// Target slot ('all', 'hair', 'clothing', 'accessory', or specific category like 'HairBack', 'Tops')
        #[arg(short, long, default_value = "all")]
        slot: String,
        /// Keep a single shared hair material instead of creating independent materials per hair category
        #[arg(long)]
        shared_hair: bool,
    },

    /// Export a raster texture layer to a PNG file (by `--slot` or explicit `--transferable-id` + `--image-id`)
    ExportTexture {
        /// Target texture slot name (e.g. Iris, Eyeline, EyeHighlight, InnerTop) — auto-resolves IDs
        #[arg(short, long)]
        slot: Option<String>,
        /// Unlock stock raster layers before resolving `--slot`
        #[arg(long)]
        unlock: bool,
        /// Include AdditionalClothingSkinAlphaMask when resolving `--slot`
        #[arg(long)]
        include_skin_masks: bool,
        #[arg(long)]
        transferable_id: Option<String>,
        #[arg(long)]
        image_id: Option<String>,
        #[arg(long)]
        node_id: Option<String>,
        #[arg(short, long)]
        out: PathBuf,
    },

    /// Import a PNG file onto an existing raster layer (by `--slot` or explicit `--transferable-id` + `--image-id`)
    ImportTexture {
        /// Target texture slot name (e.g. Iris, Eyeline, EyeHighlight, InnerTop) — auto-resolves IDs
        #[arg(short, long)]
        slot: Option<String>,
        /// Unlock stock raster layers before resolving `--slot`
        #[arg(long)]
        unlock: bool,
        /// Include AdditionalClothingSkinAlphaMask when resolving `--slot`
        #[arg(long)]
        include_skin_masks: bool,
        /// Add as a new top raster layer instead of replacing the existing first layer
        #[arg(long)]
        add_layer: bool,
        #[arg(long)]
        transferable_id: Option<String>,
        #[arg(long)]
        image_id: Option<String>,
        #[arg(long)]
        node_id: Option<String>,
        #[arg(short, long)]
        input: PathBuf,
    },

    /// Inspect or edit hair groups, materials, transforms, parameters, and spring bones
    Hair {
        #[arg(short, long, default_value = "HairFront")]
        category: String,
        /// Action: list, set, add-procedural, remove, create-material, duplicate-material, generate-bones, list-bones
        #[arg(short, long, default_value = "list")]
        action: String,
        #[arg(long)]
        node_id: Option<String>,
        /// Set guide local scale `x,y,z` (e.g. `1.0,0.85,1.0`)
        #[arg(long)]
        scale: Option<String>,
        /// Set guide local position `x,y,z` in meters
        #[arg(long)]
        pos: Option<String>,
        /// Set guide local quaternion rotation `x,y,z,w`
        #[arg(long)]
        rot: Option<String>,
        /// Set node visibility (`true` or `false`)
        #[arg(long)]
        visible: Option<bool>,
        /// Rename hair node
        #[arg(long)]
        name: Option<String>,
        /// Set group color `#RRGGBB`
        #[arg(long)]
        color: Option<String>,
        /// Target bone group count for `generate-bones` (1..100)
        #[arg(long)]
        count: Option<i32>,
        /// Grouping threshold for `generate-bones` (0.0..1.0)
        #[arg(long)]
        edge: Option<f32>,
        /// Optional JSON file of parameter changes
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Optional procedural hair `KEY=VALUE` parameter overrides (e.g. `0/1=0.35`)
        assignments: Vec<String>,
    },

    /// List or edit accessories (glasses, animal ears, tails, hats, wings)
    Accessories {
        /// Action: list, add, remove, duplicate, configure
        #[arg(short, long, default_value = "list")]
        action: String,
        #[arg(long)]
        template_id: Option<String>,
        #[arg(long)]
        instance_id: Option<String>,
        #[arg(long)]
        visible: Option<bool>,
        #[arg(long)]
        bone: Option<i32>,
        /// Local position `x,y,z`
        #[arg(long)]
        pos: Option<String>,
        /// Local scale `x,y,z`
        #[arg(long)]
        scale: Option<String>,
        /// Local quaternion rotation `x,y,z,w`
        #[arg(long)]
        rot: Option<String>,
        /// Optional JSON file of shape slider changes
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Optional accessory shape `INDEX_OR_LABEL=VALUE` pairs
        assignments: Vec<String>,
    },

    /// List or preview facial expressions (Joy, Angry, Sorrow, Surprised, Fun, Close, reset)
    Expression {
        /// Expression ID to preview (omit to list all expressions; pass 'reset' to clear)
        expression: Option<String>,
    },

    /// Frame VRoid Studio's live 3D viewport camera
    Camera {
        /// Region: face, head, upper, body, legs, feet, or reset
        #[arg(default_value = "face")]
        region: String,
        /// Angle: front, 3q_right, 3q_left, right, left, back
        #[arg(default_value = "front")]
        angle: String,
    },

    /// Capture a single-angle PNG render of the character (supports orthographic / custom FOV / transparent alpha)
    Screenshot {
        /// Output PNG file path
        #[arg(short, long, default_value = "screenshot.png")]
        out: PathBuf,
        /// View: front, three_quarter, three_quarter_left, side, side_left, back, upper_*, full_*, viewport, ui
        #[arg(short, long, default_value = "front")]
        view: String,
        /// Image resolution in pixels (256..2048)
        #[arg(short, long, default_value_t = 768)]
        size: u32,
        /// Orthographic projection (zero perspective distortion, matches 2D character sheets)
        #[arg(long)]
        ortho: bool,
        /// Custom perspective field of view in degrees (4..90, default 24)
        #[arg(long)]
        fov: Option<f32>,
        /// Custom horizontal orbit yaw angle in degrees (-180..180)
        #[arg(long)]
        yaw: Option<f32>,
        /// Custom camera pitch/elevation angle in degrees (-75..75)
        #[arg(long)]
        pitch: Option<f32>,
        /// Framing zoom factor (>1 zooms closer, <1 zooms wider; default 1.0)
        #[arg(long)]
        zoom: Option<f32>,
        /// Vertical target offset in meters
        #[arg(long, allow_hyphen_values = true)]
        y_offset: Option<f32>,
        /// Render with transparent RGBA background
        #[arg(long)]
        transparent: bool,
    },

    /// Capture a multi-angle turnaround contact sheet (default 2x2: front, three_quarter, side, full_front)
    Review {
        /// Output PNG file path
        #[arg(short, long, default_value = "review_sheet.png")]
        out: PathBuf,
        /// Comma-separated list of views (1..6)
        #[arg(short, long, value_delimiter = ',')]
        views: Vec<String>,
        /// Per-tile resolution in pixels (256..1024)
        #[arg(short, long, default_value_t = 512)]
        tile_size: u32,
        /// Render all tiles with orthographic projection (matches 2D turnaround sheets)
        #[arg(long)]
        ortho: bool,
        /// Custom perspective FOV in degrees (4..90)
        #[arg(long)]
        fov: Option<f32>,
        /// Framing zoom factor (>1 zooms closer, <1 zooms wider)
        #[arg(long)]
        zoom: Option<f32>,
        /// Vertical target offset in meters
        #[arg(long, allow_hyphen_values = true)]
        y_offset: Option<f32>,
    },

    /// Build a 3-panel `REF | VROID | OVERLAY` visual alignment & silhouette comparison sheet against a PNG/JPEG reference
    Compare {
        /// Path to reference image (.png or .jpg/.jpeg)
        #[arg(short, long = "ref")]
        reference: PathBuf,
        /// Optional crop rectangle `x,y,w,h` in pixels on the reference image
        #[arg(long)]
        crop: Option<String>,
        /// VRoid camera view to compare (e.g. front, side, back, full_front, full_side, full_back, upper_front)
        #[arg(short, long, default_value = "full_front")]
        view: String,
        /// Per-panel resolution in pixels (256..1024)
        #[arg(short, long, default_value_t = 640)]
        tile_size: u32,
        /// Use perspective camera instead of default orthographic projection
        #[arg(long)]
        perspective: bool,
        /// Perspective FOV in degrees when `--perspective` is set
        #[arg(long)]
        fov: Option<f32>,
        /// Framing zoom factor (>1 zooms closer, <1 zooms wider)
        #[arg(long)]
        zoom: Option<f32>,
        /// Vertical target offset in meters
        #[arg(long, allow_hyphen_values = true)]
        y_offset: Option<f32>,
        /// Output comparison PNG path
        #[arg(short, long, default_value = "comparison.png")]
        out: PathBuf,
    },

    /// Export character to VRM (.vrm) using VRoid's native VRM 1.0 / 0.x exporter
    ExportVrm {
        /// Output .vrm file path
        out: PathBuf,
        /// VRM spec version: 1 (VRM 1.0) or 0 (VRM 0.x)
        #[arg(long, default_value_t = 1)]
        vrm_version: u8,
        /// Character title/name in VRM metadata
        #[arg(long)]
        title: Option<String>,
        /// Author in VRM metadata
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        shrink_texture: bool,
        #[arg(long)]
        mesh_optimization: bool,
        /// Combine hair meshes in the exported VRM
        #[arg(long)]
        hair_combination: bool,
        #[arg(long)]
        no_overwrite: bool,
    },

    /// Replace editable raster layers with exact-dimension fully transparent PNGs
    TransparentTexture {
        /// One or more texture slots/categories, such as InnerTop, InnerBottom, or Tops
        #[arg(short, long, value_delimiter = ',')]
        categories: Vec<String>,
        /// Unlock stock raster layers before locating them
        #[arg(long, default_value_t = true)]
        unlock: bool,
        /// Re-export every changed layer and verify alpha_min == alpha_max == 0
        #[arg(long, default_value_t = true)]
        verify: bool,
        /// Also match AdditionalClothingSkinAlphaMask layers when filtering by slot name (default false to protect Body skin opacity)
        #[arg(long)]
        include_skin_masks: bool,
    },

    /// Audit model state, colors, texture alpha, and optional VRM rest-pose metadata
    Audit {
        /// Texture slots/categories to inspect (defaults to InnerTop, InnerBottom, Body)
        #[arg(short, long, value_delimiter = ',')]
        categories: Vec<String>,
        /// Optional VRM/GLB file to parse
        #[arg(long)]
        vrm_path: Option<PathBuf>,
        /// Unlock stock raster layers before inspecting textures
        #[arg(long)]
        unlock: bool,
        /// Also include AdditionalClothingSkinAlphaMask layers when filtering by slot name
        #[arg(long)]
        include_skin_masks: bool,
        /// Categories that must be fully transparent
        #[arg(long, value_delimiter = ',')]
        assert_transparent: Vec<String>,
        /// Categories that must be fully opaque
        #[arg(long, value_delimiter = ',')]
        assert_opaque: Vec<String>,
        /// VRM embedded material name substrings that must be fully opaque (e.g. Body)
        #[arg(long, value_delimiter = ',')]
        assert_vrm_opaque: Vec<String>,
        /// Expected skin color, e.g. #F2C8B8
        #[arg(long)]
        expected_skin_hex: Option<String>,
        /// Maximum per-channel skin tolerance in 0..=255
        #[arg(long, default_value_t = 0)]
        skin_channel_tolerance: u8,
        /// Expected character height in centimeters
        #[arg(long)]
        expected_height_cm: Option<f64>,
        /// Height assertion tolerance in centimeters
        #[arg(long, default_value_t = 0.08)]
        height_tolerance_cm: f64,
        /// Require the parsed VRM humanoid arm chains to be approximately horizontal
        #[arg(long)]
        assert_vrm_t_pose: bool,
    },

    /// Apply a declarative character JSON specification
    Spec {
        /// Character spec JSON file
        #[arg(long, short)]
        file: PathBuf,
        /// Cleanly quit the connected VRoid Studio PID (discarding unsaved state) after the spec succeeds
        #[arg(long)]
        quit_after: bool,
    },

    /// Send a raw RPC call directly to the in-process bridge (supports `--file` or `@params.json`)
    Raw {
        method: String,
        #[arg(default_value = "{}")]
        params_json: String,
        /// Read JSON parameters from file path (UTF-8 BOM safe) or '-' for stdin
        #[arg(short, long)]
        file: Option<PathBuf>,
    },
}

pub fn parse_kv_value(raw: &str) -> Value {
    if raw.eq_ignore_ascii_case("true") {
        Value::Bool(true)
    } else if raw.eq_ignore_ascii_case("false") {
        Value::Bool(false)
    } else if let Ok(i) = raw.parse::<i64>() {
        json!(i)
    } else if let Ok(n) = raw.parse::<f64>() {
        json!(n)
    } else {
        Value::String(raw.to_string())
    }
}

pub fn load_json_from_path(path: &Path) -> Result<Value> {
    let raw = if path.as_os_str() == "-" {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| anyhow!("Failed to read JSON file '{}': {e}", path.display()))?
    };
    let clean = raw.trim_start_matches('\u{feff}').trim();
    serde_json::from_str(clean).map_err(|e| anyhow!("Invalid JSON in '{}': {e}", path.display()))
}

pub fn load_json_str_or_at_file(raw: &str) -> Result<Value> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed == "-" {
        return load_json_from_path(Path::new("-"));
    }
    if let Some(rest) = trimmed.strip_prefix('@') {
        return load_json_from_path(Path::new(rest.trim()));
    }
    serde_json::from_str(trimmed).map_err(|e| {
        anyhow!(
            "Invalid inline JSON ({e}). Tip: in PowerShell, pass `--file changes.json` or `@changes.json` to avoid quote stripping."
        )
    })
}

pub fn parse_float_tuple(raw: &str, expected_len: usize, name: &str) -> Result<Vec<f32>> {
    let vals: Vec<f32> = raw
        .split(',')
        .map(|s| {
            s.trim()
                .parse::<f32>()
                .map_err(|_| anyhow!("Invalid float in --{name} '{raw}'"))
        })
        .collect::<Result<_>>()?;
    if vals.len() != expected_len {
        bail!(
            "--{name} expects {expected_len} comma-separated numbers, got '{}'",
            raw
        );
    }
    Ok(vals)
}

pub fn parse_crop_rect(raw: &str) -> Result<[u32; 4]> {
    let vals: Vec<u32> = raw
        .split(',')
        .map(|s| {
            s.trim()
                .parse::<u32>()
                .map_err(|_| anyhow!("Invalid integer in --crop '{raw}' (expected x,y,w,h)"))
        })
        .collect::<Result<_>>()?;
    if vals.len() != 4 {
        bail!("--crop expects 4 comma-separated integers `x,y,w,h`, got '{raw}'");
    }
    Ok([vals[0], vals[1], vals[2], vals[3]])
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp;

    #[test]
    fn test_bom_and_at_file_json_parsing() {
        let with_bom = "\u{feff}{\"face/EyeSet/000\": 0.42}";
        let parsed = load_json_str_or_at_file(with_bom).unwrap();
        assert_eq!(parsed["face/EyeSet/000"], json!(0.42));

        let tmp = std::env::temp_dir().join("vrm_ctl_bom_test.json");
        std::fs::write(&tmp, "\u{feff}[{\"id\":\"EyeScaleX\",\"value\":0.25}]").unwrap();
        let via_at = load_json_str_or_at_file(&format!("@{}", tmp.display())).unwrap();
        assert_eq!(via_at[0]["id"], json!("EyeScaleX"));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_mcp_tool_definitions_schema() {
        let tools = mcp::tool_definitions();
        let arr = tools.as_array().expect("tools must be array");
        assert_eq!(arr.len(), 36);
        let names: Vec<&str> = arr
            .iter()
            .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
            .collect();
        assert!(names.contains(&"vrm_doctor"));
        assert!(names.contains(&"vrm_preview_presets"));
        assert!(names.contains(&"vrm_unlock_textures"));
        assert!(names.contains(&"vrm_compare_reference"));
        assert!(names.contains(&"vrm_clean_recents"));
        assert!(names.contains(&"vrm_close"));
        for tool in arr {
            assert!(
                tool["inputSchema"]["properties"].get("pid").is_some(),
                "MCP tool '{}' must expose optional pid parameter",
                tool["name"]
            );
        }
    }

    #[test]
    fn test_crop_and_tuple_parsers() {
        assert_eq!(
            parse_crop_rect("10, 20, 640, 1280").unwrap(),
            [10, 20, 640, 1280]
        );
        assert_eq!(
            parse_float_tuple("1.0, 0.85, 1.2", 3, "scale").unwrap(),
            vec![1.0, 0.85, 1.2]
        );
    }

    #[test]
    fn test_cli_ergonomic_aliases_and_flags() {
        let c1 = Cli::try_parse_from(["vrm-ctl", "params", "--domain", "body", "--out-json", "out.json"]).unwrap();
        assert_eq!(c1.out_json.as_deref(), Some(Path::new("out.json")));
        assert!(matches!(c1.command, Commands::Params { domain_flag: Some(ref d), .. } if d == "body"));

        let c2 = Cli::try_parse_from(["vrm-ctl", "open-vroid", "foo.vroid", "--no-track-recent"]).unwrap();
        assert!(matches!(c2.command, Commands::Open { ephemeral: true, .. }));

        let c3 = Cli::try_parse_from(["vrm-ctl", "create-avatar", "female"]).unwrap();
        assert!(matches!(c3.command, Commands::Create { .. }));

        let c4 = Cli::try_parse_from(["vrm-ctl", "save-vroid", "out.vroid"]).unwrap();
        assert!(matches!(c4.command, Commands::Save { .. }));

        let c5 = Cli::try_parse_from(["vrm-ctl", "presets", "--area", "hair", "-c", "HairFront"]).unwrap();
        assert!(matches!(c5.command, Commands::Presets { area_flag: Some(ref a), .. } if a == "hair"));

        let c6 = Cli::try_parse_from(["vrm-ctl", "export-texture", "--slot", "Iris", "-o", "iris.png"]).unwrap();
        assert!(matches!(c6.command, Commands::ExportTexture { slot: Some(ref s), .. } if s == "Iris"));

        let c7 = Cli::try_parse_from(["vrm-ctl", "import-texture", "--slot", "Eyeline", "-i", "eye.png"]).unwrap();
        assert!(matches!(c7.command, Commands::ImportTexture { slot: Some(ref s), .. } if s == "Eyeline"));

        let c8 = Cli::try_parse_from(["vrm-ctl", "spec", "--file", "char.json", "--quit-after"]).unwrap();
        assert!(matches!(c8.command, Commands::Spec { quit_after: true, .. }));

        let c9 = Cli::try_parse_from(["vrm-ctl", "doctor"]).unwrap();
        assert!(matches!(c9.command, Commands::Doctor));
    }
}
