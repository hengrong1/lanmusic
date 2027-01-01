# LanMusic

本地优先的桌面音乐播放器：本地 / WebDAV 音乐库 + 在线音源（公开搜索 + 自定义音源脚本）。
技术栈：**Tauri 2 + Vue 3 + TypeScript + Rust + SQLite**。

> 产品设计文档见 [docs/产品设计文档.md](docs/产品设计文档.md)。
> 当前版本 **0.6.2**；已上线**在线音源**（内置公开搜索 + 用户自行导入的自定义音源脚本：搜索 / 播放 / 下载）。

## 界面预览

| 亮色 | 暗色 | 自定义背景 | 播放页 |
|:---:|:---:|:---:|:---:|
| ![亮色](docs/screenshots/light.png) | ![暗色](docs/screenshots/dark.png) | ![自定义背景](docs/screenshots/custom-background.png) | ![播放页](docs/screenshots/nowplaying.png) |

> 预览基于真实曲库数据；自定义背景为设置 → 外观中选定的背景图效果，其余界面可在运行应用后自行查看。

## 主要能力

- **音乐库**：本地文件夹与 WebDAV 来源、增量扫描、快速导入、目录监听、跳过目录、文件夹视图（按音乐源分组）、艺人拆分 / 合并、中文拼音排序、已移除歌曲留底与还原
- **播放与音效**：队列与四种播放模式、倍速、淡入淡出、10 段均衡器、ReplayGain 音量归一化、睡眠定时器、阻止休眠、MV、全屏播放页
- **歌词**：外挂 `.lrc` / `.qrc` / 内嵌歌词、优先级可调、逐字高亮（QRC / A2 / 多标签 LRC）、音译 / 译文副行、歌词校准、桌面歌词浮窗；播放页重搜歌词 / 封面支持多平台搜索与预览确认，本地曲目可选写入音频文件标签
- **整理与统计**：歌单（简介 / 排序 / 封面 / 批量操作）、喜欢 / 最近播放、多字段与拼音搜索、听歌统计与音乐库体检、性能诊断
- **在线音乐**：酷我 / 酷狗 / QQ / 网易公开搜索；自定义音源脚本（Worker 沙箱、单选生效、在线导入更新）；在线播放代理；逐字歌词与翻译 / 罗马音；流式下载并写入标签
- **界面与桌面集成**：主题与 12 组主题色、自定义背景、播放页布局、专注模式、动效偏好、可配置侧栏入口、系统托盘、系统级「正在播放」（Windows SMTC / macOS Now Playing / Linux MPRIS）、macOS 菜单栏与 Touch Bar 歌词、任务栏缩略图、全局快捷键、应用内更新

完整说明见 [docs/功能特性.md](docs/功能特性.md)。

## 技术栈

| 层 | 技术 |
|---|---|
| 桌面框架 | Tauri 2（Rust 后端 + 系统 WebView，托盘 + 自定义流协议） |
| 前端 | Vue 3.5 + TypeScript 5.9 + Pinia 4 + Tailwind CSS 4 + GSAP 3 + Solar Icons + ECharts 6 |
| 后端 | Rust（edition 2021）· rusqlite（bundled SQLite，WAL）· lofty · reqwest · quick-xml · souvlaki · notify |
| 构建 | Vite 8 + vue-tsc（严格模式，`noUnusedLocals` 等） |

## 环境要求

- Node 22+（包管理器 pnpm，见 `packageManager` 字段）
- Rust 1.85+（含各平台 WebView 运行时）

## 快速开始

```bash
pnpm install          # 前端依赖
pnpm start            # 启动桌面应用开发模式（首次需编译 Rust，约 2-3 分钟）
pnpm desktop          # 构建发布版可执行文件（前端资源内嵌进 exe，无打包步骤）
```

> 开发模式使用**独立的数据目录**（`com.lanmusic.desktop.dev`，见 `src-tauri/tauri.dev.conf.json`），
> 与安装版的 `com.lanmusic.desktop` 完全隔离：曲库、设置、封面缓存、日志、单实例锁互不干扰，两个版本可同时运行。

## 常用命令

| 命令 | 说明 |
|---|---|
| `pnpm start` | 桌面应用开发模式（= `tauri dev` + dev 隔离配置） |
| `pnpm dev` | 仅启动 Vite 前端（浏览器调试，无 Tauri 壳） |
| `pnpm desktop` | 构建发布版可执行文件（Windows 安装包另走 `installer/build.ps1`） |
| `pnpm build` | 产物构建（含类型检查 + Vite 打包） |
| `pnpm typecheck` | 前端 TypeScript 类型检查（`vue-tsc --noEmit`） |
| `pnpm test` | 运行 Rust 单元测试（`cargo test`） |
| `pnpm test:unit` | 前端纯函数单测、Worker 沙箱测试与播放器在线状态机测试 |
| `pnpm test:e2e` | Playwright 端到端测试（`tests/e2e/`） |
| `pnpm clippy` | Rust lint 检查 |
| `pnpm fmt` / `pnpm fmt:check` | Rust 代码格式化 / 仅检查 |
| `pnpm verify` | 提交前一键校验（typecheck + test:unit + test + clippy） |

## 文档导航

| 文档 | 内容 |
|---|---|
| [docs/功能特性.md](docs/功能特性.md) | 全部功能细节、支持的格式、配套工具推荐 |
| [docs/架构设计.md](docs/架构设计.md) | 目录结构、架构图与核心机制、IPC 命令、事件、数据库、前端持久化、安全与数据位置 |
| [docs/开发与发布.md](docs/开发与发布.md) | 开发约定、Windows 安装包与 CI 打包、故障排查、已知取舍、免责声明 |
| [docs/产品设计文档.md](docs/产品设计文档.md) | 产品设计文档 |

## 免责声明（摘要）

- 本软件是一款**本地音乐播放器**，本身不内置任何音源脚本，也不内置任何歌曲的下载或取链逻辑；
- 「在线音乐」搜索仅调用各平台公开搜索接口获取曲目元数据；播放与下载所用的音频地址完全由用户自行导入的第三方音源脚本返回，本软件无法校验其准确性与合法性；
- 音乐文件、歌词、封面等版权内容均需用户自行合法获取；使用本软件产生的一切行为及后果由用户自行承担；
- 本项目仅供学习与技术交流使用，不得用于任何商业用途。完整声明见 [docs/开发与发布.md](docs/开发与发布.md#免责声明)。
