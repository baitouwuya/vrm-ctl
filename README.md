中文 | [English](README.en.md) | [日本語](README.ja.md)

# vrm-ctl

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

面向 Windows 与 macOS 的本地 **VRoid Studio** 自动化工具，提供 **CLI 命令行** 与 **MCP Server（stdio）** 双接口，用于通过命令或 AI Agent 完成角色塑形、预设挑选、配色与贴图编辑、多角度复核对比、`.vroid` 保存及 `.vrm` 导出。

> **前置要求与免责声明**
> - **支持平台**：Windows 10/11（`x86_64`）与 macOS（Apple Silicon `arm64` / `x86_64`）。
> - **非官方项目**：`vrm-ctl` 为独立第三方工具，与 **pixiv Inc.**（VRoid / VRoid Studio）及 **VRM Consortium**（VRM）无任何官方关联、授权或背书。
> - **需自行安装 VRoid Studio**：本仓库不包含也不再分发 VRoid Studio 的任何程序、模型、贴图或预设。请先通过 [VRoid 官网](https://vroid.com/studio) 或 Steam 安装客户端；如安装在非默认路径，Windows 可设置 `VROID_STUDIO_EXE`，macOS 可设置 `VROID_STUDIO_APP`（或 `VROID_STUDIO_EXE`）。
> - **本地使用与合规**：仅驱动用户本机已安装的客户端，不修改 VRoid Studio 安装目录；请自行遵守目标软件的使用条款与当地法律法规。

## 功能概览

- **模型生命周期与多实例管理**：支持启动客户端、新建素体（`female` / `male`）、打开/保存/关闭 `.vroid`、撤销/重做（`undo` / `redo`）、安全退出（`quit`）、浏览与打开开始界面模型、清理临时或失效的最近记录（`clean-recents` / `--ephemeral`），以及多实例隔离运行（`--new-instance`、`--pid`）。
- **捏脸塑形与身高控制**：支持查询、重置和批量修改脸部、身体、服装、通用与表情参数（`params` / `set` / `reset`），跨语言稳定匹配参数键名，支持超限调节（`--overdrive`）与按厘米精确校准身高（`height` / `--tolerance-cm`）。
- **预设浏览与缩略图网格**：按分类检索并应用脸部、发型、服装与体型预设（`presets` / `apply-preset`），支持生成带编号的预设缩略图网格（`preset-sheet`），便于快速对比挑选。
- **配色与贴图编辑**：查询并修改皮肤、瞳色、发色、服装及材质颜色（`colors` / `set-color`）；一键解锁可编辑贴图与材质（`unlock-textures`），按槽位（`--slot`）导出或导入 PNG 贴图（`export-texture` / `import-texture`），以及生成并校验全透明贴图（`transparent-texture`）。
- **发型、配饰、表情与相机**：支持调整发型与配饰（`hair` / `accessories`）、切换表情（`expression`）及控制预览相机视角（`camera`）。
- **截图、多视角复核与参考图对比**：支持透视/正交（`--ortho`）及透明背景（`--transparent`）截图（`screenshot`），一键输出多视角复核图（`review`），以及与 2D 设定参考图生成并排 + 轮廓叠加对比图（`compare`）。
- **VRM 导出**：导出 VRM 1.0 或 VRM 0.x 模型（`export-vrm`），支持元数据配置、网格/贴图优化与头发合并（`--hair-combination`）。
- **角色审计与声明式批量工作流**：
  - `audit`：自动校验当前角色状态、身高、颜色、贴图透明度及导出后的 VRM 模型（骨骼、网格、T-pose 与不透明度断言）。
  - `spec`：通过单个 JSON 配置文件端到端完成建模、预设、调参、配色、换贴图、保存、导出与审计；CLI 同时支持 `--file` JSON 参数输入与 `--out-json` 结构化输出。
- **MCP Server（`vrm-ctl mcp`）**：通过 `stdio` 提供 **36 个结构化工具** 与捏脸工作流提示词，支持多实例 `pid` 指定，截图、预设网格、复核图与参考对比图均以原生 `image/png` 返回。

## 编译与环境检查

需要已安装 Rust 工具链：

```bash
cargo build --release
```

编译产物位于：
- **Windows**：`target\release\vrm-ctl.exe`
- **macOS**：`target/release/vrm-ctl`

运行以下命令检查本机 VRoid Studio 与运行环境状态：

```bash
vrm-ctl doctor
```

## 快速开始（CLI）

```bash
# 1. 启动 VRoid Studio 并新建女性素体（已有实例时可加 --new-instance）
vrm-ctl launch --create female

# 2. 生成发型预设缩略图网格，挑选后按编号应用
vrm-ctl preset-sheet hair -c HairSet --limit 20 -o hair_presets.png
vrm-ctl apply-preset --area hair --category HairSet --index 15

# 3. 搜索并修改塑形参数与身高（支持 --file 传入 JSON）
vrm-ctl params face --search chin
vrm-ctl set --overdrive EyeScaleX=0.18 ChinRoundness=0.35
vrm-ctl set --file changes.json
vrm-ctl height 160

# 4. 解锁并导入/导出贴图、调整配色
vrm-ctl export-texture --slot Iris --unlock -o iris.png
vrm-ctl import-texture --slot Iris -i custom_iris.png
vrm-ctl set-color "colors/FaceSkin/MainColor=#FFF0E9"

# 5. 生成正交多视角复核图、参考图对比，并导出 VRM 1.0
vrm-ctl review --ortho -o review_ortho.png
vrm-ctl compare --ref ref_sheet.jpg --crop 0,0,700,2048 --view full_front -o compare.png
vrm-ctl export-vrm ./output/character.vrm --vrm-version 1

# 6. 清理开始界面中的临时或失效历史记录
vrm-ctl clean-recents
```

## 声明式工作流（`spec`）

使用 `vrm-ctl spec --file character.json`（可选 `--quit-after`）即可一次性执行完整角色构建流程：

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
    { "domain": "face", "changes": [{ "id": "EyeScaleX", "value": 0.12 }] }
  ],
  "height_cm": 158.0,
  "colors": {
    "colors/FaceSkin/MainColor": "#FFF0E9",
    "colors/BodySkin/MainColor": "#FFF0E9",
    "colors/Iris/RightEye": "#8EB8E0",
    "colors/Iris/LeftEye": "#F5B427"
  },
  "textures": [
    { "slot": "Iris", "path": "./custom_iris.png" }
  ],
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

## MCP 配置

macOS：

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

Windows：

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

## 许可证

本项目基于 [Apache License 2.0](LICENSE) 开源。商标免责声明及第三方声明详见 [NOTICE](NOTICE)。
