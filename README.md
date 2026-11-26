# vrm-ctl (v0.3.0)

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

通过 **CLI 命令行** 与 **MCP Server（stdio）** 驱动用户本机已安装的 **VRoid Studio** 桌面客户端，完成角色塑形、预设缩略图速览、配色与内存级贴图/材质编辑、发型/配饰调整、正交三视图对齐复核、`.vroid` 保存与 `.vrm`（VRM 1.0 / 0.x）导出的本地自动化控制程序。

> **前置要求与免责声明（Prerequisites & Disclaimer）**
> - **支持平台**：Windows 10/11（x86_64）与 macOS（Apple Silicon `arm64` / `x86_64`）。
> - **非官方项目**：`vrm-ctl` 为独立开发的第三方本地互操作工具，与 **pixiv Inc.**（VRoid / VRoid Studio）及 **VRM Consortium**（VRM）均无任何官方关联、授权、赞助或背书。
> - **必须自行下载安装 VRoid Studio**：本仓库**不包含、不打包、也不再分发** VRoid Studio 的任何可执行文件、3D 模型、贴图、预设素材或本地化词条表。使用前请自行前往官方渠道（[VRoid 官网](https://vroid.com/studio) 或 Steam）下载并安装 VRoid Studio；如安装在非默认目录，Windows 可通过 `VROID_STUDIO_EXE` 指定 `VRoidStudio.exe` 路径，macOS 可通过 `VROID_STUDIO_APP`（或 `VROID_STUDIO_EXE`）指定 `VRoidStudio.app` 路径。
> - **本地合规边界**：仅面向用户本机合法安装客户端的自动化辅助，不修改 VRoid Studio 安装目录中的任何文件，不绕过任何付费墙或 DRM 机制；使用者需自行评估并遵守目标软件的使用条款与当地法律法规。如权利人认为本仓库存在任何不妥，请通过 GitHub 联系维护者，我们将第一时间核查并处理。

## 核心架构与特性

- **进程内 IL2CPP 原生桥接（零键鼠模拟、零窗口遮挡干扰、编译零锁死）**：
  - **Windows**：注入前自动将 `vrm_bridge.dll` 按 PID 暂存至 `%LOCALAPPDATA%\vrm-ctl\runtime\vrm_bridge_<pid>.dll`，因此即使 VRoid Studio 正在运行，`target\release\vrm_bridge.dll` 也绝不会被进程锁死，随时可重新编译。
  - **macOS**：启动时通过 APFS 写时复制（`cp -cR`，失败回退 `cp -R`）将原始 `VRoidStudio.app` 缓存暂存至 `~/Library/Application Support/vrm-ctl/runtime/VRoidStudio.app`（按版本与元数据缓存，绝不修改原始 `.app`），移除隔离属性并仅对主包执行 ad-hoc 签名（`codesign --force --sign -`，保持 `GameAssembly.dylib` 与 `data.unity3d` CoW 共享），再通过 `DYLD_INSERT_LIBRARIES` 加载暂存的 `libvrm_bridge.dylib` 启动；若用户外部手动启动了未桥接的原版签名客户端，`doctor` / `status` 会给出明确诊断（请退出后执行 `vrm-ctl launch`，或使用 `vrm-ctl launch --new-instance`）。
  - **不修改 VRoid Studio 安装目录**，无需手动安装 BepInEx、Python、Frida 或 Node.js。
  - 自动开启后台运行（`RunInBackgroundUtil` + `Application.runInBackground = true`），CLI 与 MCP 均支持多实例隔离（`--new-instance` / `new_instance` 与 `--pid` / `pid`），并内置 `doctor` 协议版本与 IL2CPP 符号体检。
- **单一可执行文件双接口（CLI + MCP）**：
  - **CLI 模式**：支持 `status`、`doctor`、`launch`、`start-models`、`open-start-model`、`clean-recents`、`create`、`open`、`save`、`close`、`params`、`set`、`reset`、`height`、`presets`、`preset-sheet`、`apply-preset`、`colors`、`set-color`、`textures`、`unlock-textures`、`export-texture`、`import-texture`、`transparent-texture`、`audit`、`spec`、`hair`、`accessories`、`expression`、`camera`、`screenshot`、`review`、`compare`、`export-vrm`、`undo`、`redo`、`quit`。
  - **PowerShell 安全参数读取**：`set`、`set-color`、`hair`、`accessories`、`raw` 均支持 `--file changes.json` 或 `@changes.json`（自动剥离 PowerShell `Out-File -Encoding utf8` 产生的 UTF-8 BOM，彻底避免引号丢失）；全局 `--out-json <PATH>` 直接写出标准无 BOM UTF-8 JSON。
  - **MCP Server 模式（`vrm-ctl mcp`）**：通过 `stdio` 暴露 **36 个结构化工具**（全量支持可选 `pid` 多实例隔离，`vrm_launch` 支持 `new_instance`）与捏脸工作流提示词；含 `vrm_doctor`、`vrm_quit`、`vrm_make_transparent_texture`、`vrm_audit_character`、`vrm_apply_spec`，截图、预设缩略图网格、多角度复核图与参考图对比图均以原生 MCP `image/png` 内容块返回。
- **针对 Agent 与批量工作流的专项能力**：
  1. **秒级预设缩略图网格（`preset-sheet` / `vrm_preview_presets`）**：直接从运行中客户端的 AssetBundle 内存读取 `thumbnail.png` 合成带 `#index` 编号与高亮边框的拼图（16~36 个预设仅需 `<0.3s`，无需逐个穿戴截图）。
  2. **预设贴图与独立材质一键解锁（`unlock-textures` / `textures --unlock`）**：自动将旧版 `TransferableMaterial` 发型按部位（`HairFront` / `HairBack` / `HairSideburns` 等）转换为独立 `SharedHairMaterial` 并初始化 `MainTex` / `HighlightTex` 图层，同时解锁服装/配饰图层，暴露材质级 `Color` / `ShadeColor` / `OutlineColor` / `EmissionColor`，无需手动拆改 `.vroid` 二进制 `data.bin`。
  3. **跨语言稳定滑杆键名（`key` + `en_label`）**：无论客户端界面设为中文、日文或英文，`params` 始终返回底层稳定 `key`（如 `EyeScaleX`、`ChinRoundness`）与可读英文标签，`set` 支持按 `id`、`key`、`en_label` 或当前语言名称匹配，且 `--overdrive` 支持 `±5x` 超限塑形。
  4. **正交相机与三栏参考图轮廓对比（`compare` / `vrm_compare_reference`）**：`screenshot` 与 `review` 支持 `--ortho` 正交投影、`--fov`、`--zoom`、`--transparent`；`compare` 原生支持 PNG/JPEG 参考图裁剪，一键输出 `REF | VROID (ORTHO) | OVERLAY`（含青色剪影边缘与 10%/25%/50%/75%/90% 比例标尺线）。
  5. **开始界面最近模型防污染与一键清理（`clean-recents` / `--ephemeral`）**：位于 `Temp\`、`scratch\`、`Staging\` 的临时 `.vroid` 打开/保存默认不写入开始界面最近列表；`clean-recents` 支持在线或离线清理失效路径、临时路径及残留 `history_temp` 缓存。
  6. **热切换模型防崩修复**：修复已打开模型状态下执行 `create` / `open` / `close` 时 `ScreenNavigation` 栈清理导致的 `DeinitializeCurrentFile` 异常。

## 目录结构

```text
vrm-ctl/
├── LICENSE                     # Apache License 2.0
├── NOTICE                      # 商标免责与第三方架构参考声明
└── crates/
    ├── vrm-protocol/           # 本地桥接协议 (v0.3.0)、色彩解析、键名可读化与临时路径识别
    ├── vrm-bridge/             # vrm_bridge.dll / libvrm_bridge.dylib：IL2CPP 反射、主线程调度、分域 ops
    └── vrm-ctl/                # vrm-ctl CLI & MCP：cli / main / client / platform (windows/macos) / mcp / review / spec
```

> 可选扩展：如需自定义的预设描述或参数别名映射，可在 Windows `%LOCALAPPDATA%\vrm-ctl\assets\` 或 macOS `~/Library/Application Support/vrm-ctl/assets/` 下自行放置 `preset_labels.json` / `i18n_en.json`，或通过环境变量 `VRM_CTL_PRESET_LABELS_JSON` / `VRM_CTL_I18N_JSON` 指定路径；默认无需任何外部词表即可正常运行。

## 编译与测试

```bash
cargo test
cargo build --release
```

- **Windows**：产物位于 `target\release\vrm-ctl.exe` 与 `target\release\vrm_bridge.dll`（同一目录自动发现，或用 `VRM_BRIDGE_DLL` 指定）。
- **macOS**：产物位于 `target/release/vrm-ctl` 与 `target/release/libvrm_bridge.dylib`（同一目录自动发现，或用 `VRM_BRIDGE_DYLIB` 指定）。macOS 自动搜索 `/Applications/VRoidStudio.app`、`~/Applications/VRoidStudio.app` 及 Steam 目录，也可用 `VROID_STUDIO_APP` 覆盖。

运行 `vrm-ctl doctor` 可检查本机 VRoid Studio 安装状态、桥接库与依赖环境。

## MCP 客户端接入配置

Windows 示例：

```json
{
  "mcpServers": {
    "vrm-ctl": {
      "command": "<path-to-vrm-ctl>\\target\\release\\vrm-ctl.exe",
      "args": ["mcp", "--auto-launch"]
    }
  }
}
```

macOS 示例：

```json
{
  "mcpServers": {
    "vrm-ctl": {
      "command": "<path-to-vrm-ctl>/target/release/vrm-ctl",
      "args": ["mcp", "--auto-launch"]
    }
  }
}
```

## CLI 常用示例

```powershell
# 1. 启动本地已安装的 VRoid Studio 并新建女性素体（已有实例时可加 --new-instance 独立启动）
vrm-ctl launch --create female

# 2. 秒级导出 20 个预设缩略图网格，直观挑选后再应用
vrm-ctl preset-sheet hair -c HairSet --limit 20 -o hair_presets.png
vrm-ctl apply-preset --area hair --category HairSet --index 15

# 3. 跨语言搜索并批量修改捏脸滑杆（支持 --file 读取 JSON，无惧 PowerShell 引号转义）
vrm-ctl params face --search chin
vrm-ctl set --overdrive EyeScaleX=0.18 ChinRoundness=0.35
vrm-ctl set --file changes.json

# 4. 一键解锁发型/服装预设的独立材质与图层，直接在内存中改渐变贴图和阴影/描边色
vrm-ctl textures --slot Hair --unlock
vrm-ctl export-texture --transferable-id __base__ --image-id <IID> -o hair_main.png
vrm-ctl import-texture --transferable-id __base__ --image-id <IID> --node-id <NID> -i hair_ombre.png
vrm-ctl colors --search HairMaterial
vrm-ctl set-color "colors/HairMaterial/<MAT_ID>/_ShadeColor=#E0CCB3"

# 5. 正交四宫格复核图 & 与 2D 设定图三栏剪影对齐对比（原生支持 JPG/PNG）
vrm-ctl review --ortho -o review_ortho.png
vrm-ctl compare --ref ref_sheet.jpg --crop 0,0,700,2048 --view full_front -o compare.png

# 6. 清理开始界面的临时/失效历史记录（在线或离线均可执行）
vrm-ctl clean-recents
```

## Stage 0 批量工作流

CLI 和 MCP 共用同一套工作流实现，避免参数与诊断漂移：

- 全局 `--expected-model <TOKEN>` 会传给所有支持模型令牌校验的读写 RPC；全局 `--out-json <PATH>` 可直接写出标准无 BOM UTF-8 JSON（避免 Windows PowerShell `>` 重定向产生 UTF-16LE）；`height` 支持 `--tolerance-cm`，`export-vrm` 支持 `--hair-combination`。
- `export-texture` / `import-texture`（及 MCP 同名工具）支持 `--slot <SLOT>`（如 `--slot Iris`、`--slot Eyeline`、`--slot EyeHighlight`，可选 `--unlock`），按槽位自动定位图层一键导出 UV 模板或回填定制 PNG，无需手动拼 40 位 `transferable_id` / `image_id` / `node_id`。
- `transparent-texture` / `vrm_make_transparent_texture` 只操作明确的可编辑图层，按原图尺寸生成全透明 RGBA8 PNG，并可重新导出验证 `alpha_min == alpha_max == 0`。按槽位名（如 `InnerTop` / `InnerBottom`）匹配时默认自动排除 `AdditionalClothingSkinAlphaMask` 皮肤遮罩层，避免误将素体 `Body` 皮肤抠透明（如需显式操作遮罩层可传 `--include-skin-masks` 或精确 `transferable_id`）。
- `audit` / `vrm_audit_character` 汇总状态、身高、穿戴部件、颜色、贴图 alpha 指标以及可选 VRM GLB（JSON + BIN 块）检查（含 `humanoid_bone_count`、`mesh_names`、T-pose 水平对齐、以及内嵌材质 PNG alpha 指标），支持 `--assert-transparent`、`--assert-opaque`、`--assert-vrm-opaque Body`、肤色、身高与 T-pose 断言。
- `spec --file character.json [--quit-after]` / `vrm_apply_spec` 支持 `source`、带标签的 `presets`（`apply`/`apply_preset`、`clear_preset`、`transparent_texture`）、**多域 `params`**（单对象、域块数组 `[{domain, changes}, ...]` 或 `{body, face, ...}` 映射）、身高、颜色（可选 `ignore_unavailable_colors: true`）、**`textures`（同时支持透明替换与自定义 PNG 导入，如 `[{"slot": "Iris", "path": "custom_iris.png"}]`）**、保存（默认 `track_recent: false` 防污染开始界面）、复核、VRM 导出、最终审计与 `quit_after`。`clear_preset` 严格调用内置 preset；没有内置 clear preset 时不会静默改用透明贴图。
- `quit --discard` / `vrm_quit(discard=true)` 在桥接 RPC 超时或进程不退出时（默认优雅等待 1.5s，可通过 `--grace-ms` 调整）只终止已连接的目标 PID，并返回 `bridge_error` 与验证过的退出元数据；不带 discard 时永远不会强制终止。

示例 `character.json`：

```json
{
  "source": { "create": "female" },
  "presets": [
    { "action": "apply", "preset_id": "face/EyeSet/6815d16be2f251ecf3dd6d1aa9615186f82f70a0.transferablegroup" },
    { "action": "clear_preset", "preset_id": "clothing/Tops/none" },
    { "action": "transparent_texture", "categories": ["InnerTop", "InnerBottom"], "verify": true }
  ],
  "params": [
    { "domain": "body", "changes": [{ "id": "body/WholeBody/003", "value": 0.20 }] },
    { "domain": "face", "changes": [{ "id": "Level2Eye_EyeSizeXShrink|Level2Eye_EyeSizeX", "value": 0.12 }] }
  ],
  "height_cm": 158.0,
  "tolerance_cm": 0.08,
  "ignore_unavailable_colors": true,
  "colors": {
    "colors/FaceSkin/MainColor": "#FFF0E9",
    "colors/BodySkin/MainColor": "#FFF0E9",
    "colors/Iris/RightEye": "#8EB8E0",
    "colors/Iris/LeftEye": "#F5B427"
  },
  "save_vroid": { "path": "./output/character.vroid", "overwrite": true },
  "export_vrm": { "path": "./output/character.vrm", "version": 1 },
  "audit": {
    "assert_transparent": ["InnerTop", "InnerBottom"],
    "assert_vrm_opaque": ["Body"],
    "expected_height_cm": 158.0,
    "assert_vrm_t_pose": true
  }
}
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) for trademark disclaimers and third-party notices.
