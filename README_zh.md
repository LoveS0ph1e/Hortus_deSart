# Hortus deSart

[English](README.md)

**Hortus deSart** 是为《艾尔登法环：黑夜君临》（*Elden Ring: Nightreign*）打造的零侵入局内换装插件，基于 [ModEngine 3](https://github.com/garyttierney/me3) 运行。

其会在游戏原生菜单的标签栏末尾追加一页 **「外观」（Appearance）**。任何采用独立四位部件号打包的皮肤，都可以随时在全部十位渡夜者身上热切换——既无需挤占原版服装槽位，又不用改动 `regulation.bin` 或 `.gfx` 文件，也不会向存档写入任何数据。

## 核心特性

| 维度 | 能力说明 |
| :--- | :--- |
| **原生菜单融合** | 运行时向游戏 `MainDialog` 尾插「外观」页签，原生支持页签滚动、自由光标与原版悬停/确认音效；可选通过 Scaleform 原生注入 `appearance_icon.png` 顶栏图标（缺省自动回退游戏自带梳妆镜图标）。 |
| **1:1 原生布局** | 在 `16:9`、`16:10`、`21:9` 全分辨率下按居中 4K 舞台等比对齐原版左侧「装备」栏（采用 `4 × 2` 网格，超 8 套支持滚轮翻页）与武器详情卡位；光标悬停/方向键预览，左键 / `Enter` / `F` 穿戴。 |
| **真资产与 HDR** | 运行时免密钥读取原版 `SB_In_Game_0/1` 硬件 BC7 贴图与 Scaleform `DefineFont3` 矢量字形（按需光栅化），自动适配 SDR 与 HDR（`R10G10B10A2` ST.2084 PQ 与 `R16G16B16A16F` scRGB）。 |
| **独立角色质感** | 可选配 `sound_profile`（如女爵-黑暗的高跟鞋“哒哒”踏地声）、`blood_vfx`（红/蓝/白血）、`suppress_ceramics`（抑制哈基蜗受击的瓷偶火花）与 `footprint_decal`（重靴/鸟爪/赤足等脚印），默认全部继承原职业。 |
| **兜底与零叠加模式** | 保留抗中英文输入法硬件扫描码热键（`Ctrl+'`、`Ctrl+/`、`Ctrl+\`）随时在菜单外操作；将 `OverlayUI` 设为 `0` 时可彻底跳过 DX12 钩子，仅以纯热键运行。 |

## 安装与使用

Hortus deSart 以单个原生 DLL 形式由 ModEngine 3（`me3`）加载。

- **ME3 Manager**：直接将插件包（或兼容皮肤整合包）的 `.zip` 拖入窗口，弹出导入提示时点击 **「合并」** 即可（`Hortus_deSart/hortus_desart/` 伴生目录会自动一并导入）。
- **命令行 / 手动配置**：将插件目录与兼容皮肤目录放在 `.me3` 配置旁：

```text
配置目录/
├── Launch_Nightreign.me3
├── Hortus_deSart/
│   ├── hortus_desart.dll
│   └── hortus_desart/
│       ├── config.ini
│       ├── appearance_icon.png   # 可选：顶部标签栏图标
│       └── default_icon.png      # 可选：「默认外观」槽位中央徽章
└── ExampleSkin/
    ├── wardrobe_skin.json
    ├── preview.png
    └── parts/
        ├── am_m_4045.partsbnd.dcx
        ├── bd_m_4045.partsbnd.dcx
        ├── hd_m_4045.partsbnd.dcx
        ├── lg_m_4045.partsbnd.dcx
        └── *_l.partsbnd.dcx
```

最简 `.me3` 配置示例：

```toml
profileVersion = "v1"

[[supports]]
game = "nightreign"

[[natives]]
path = "./Hortus_deSart/hortus_desart.dll"

[[packages]]
id = "ExampleSkin"
path = "./ExampleSkin"
```

通过命令行 `me3 launch --profile Launch_Nightreign.me3` 启动（若已关联 `.me3` 文件亦可直接双击启动）。

## 操作与配置

进入游戏后按 `Esc` 打开系统菜单，一路按 `F2` / `RB` 或用鼠标点击末尾的 **「外观」** 标签：

- **鼠标悬停 / 方向键**：在详情卡中预览对应皮肤；
- **左键点击 / `Enter` / `F`**：立即穿戴当前聚焦皮肤（0 号槽恢复原皮）；
- **`R`**：在面板打开时快捷恢复当前渡夜者原皮；
- **兜底热键**（菜单外、动作中可用）：
  - `Ctrl+'` — 开关独立兜底外观面板
  - `Ctrl+/` — 轮询切换下一套皮肤
  - `Ctrl+\` — 恢复当前角色原皮

配置文件位于 `Hortus_deSart/hortus_desart/config.ini`（兼容直接放在 DLL 同级的 `hortus_desart.ini`）：

```ini
[General]
OverlayUI = 1
Language = auto
HdrPaperWhiteNits = 200.0

[Hotkeys]
TogglePanel = Ctrl+'
CycleNext = Ctrl+/
ResetVanilla = Ctrl+\
```

- `OverlayUI`：设为 `0` 进入纯热键模式，完全不挂载 DX12 渲染层；
- `Language`：`auto`（自动随系统）、`en` 或 `zh`；
- `HdrPaperWhiteNits`：HDR 模式下 UI 纸白参考亮度（`80.0`–`400.0`）。

## 从源码编译

需要 Windows 环境、Rust 稳定版工具链（`x86_64-pc-windows-msvc`）以及含 Windows 11 SDK 的 Visual Studio C++ 生成工具。

```powershell
cargo test --workspace
cargo build --release
```

编译产物位于 `target/release/hortus_desart.dll`。

如需针对本机《艾尔登法环：黑夜君临》零售客户端运行只读特征码与归档核验测试（标记为 `#[ignore]`），可在非默认 Steam 路径下设置 `NIGHTREIGN_GAME_DIR` 环境变量指向 `Game` 目录后执行：

```powershell
cargo test -p hortus_desart -- --ignored --nocapture
```

## 文档导览

| 文档 | 内容说明 |
| :--- | :--- |
| [`docs/skin-authoring.md`](docs/skin-authoring.md) | 皮肤作者接入规范（`wardrobe_skin.json` 字段、透明美术素材、脚步/血色/脚印预设与打包清单） |
| [`docs/architecture.md`](docs/architecture.md) | 技术架构说明（零侵入换装链路、原生 Scaleform 融合、`DefineFont3`、DX12 HDR 渲染与体感钩子） |

## 示范皮肤

- [莱娅 / Leva（《少女前线 2》）— Hortus deSart 独立示范包](https://github.com/LoveS0ph1e/Hortus_deSart_Leva)：独立示范皮肤仓（仅作外链参考，本代码仓不包含任何第三方模型与美术资产）。

## 致谢与许可

- 仓库内 `vendor/hudhook/` 包含基于 MIT 协议的 [`hudhook`](vendor/hudhook/LICENSE)（`0.8.3`，`Copyright (c) 2020-2024 Andrea Venuta`）的最小化本地补丁，用于支持动态 DX12 交换链格式、ST.2084 PQ / scRGB HDR 输出与精细化消息拦截。
- 感谢 Gary Tierney 开发的 [ModEngine 3](https://github.com/garyttierney/me3) 及其模组社区生态。
- 本仓库**不包含**任何受版权保护的游戏素材、贴图、字体、模型或第三方画作。*Elden Ring: Nightreign* 为 FromSoftware, Inc. 与 Bandai Namco Entertainment Inc. 之注册商标，本项目为独立非商业社区工具，与官方无任何隶属关系。
