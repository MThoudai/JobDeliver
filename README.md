# JobDeliver · 求职助手

**v1.0.0 · Windows x64 · Edge / Chrome · MIT**

JobDeliver 把采集、筛选和投递分开。你可以先在本地整理岗位，暂缓暂时不考虑的公司，核对简历，再确认要联系的招聘方。

> **平台使用限制**
> [BOSS 直聘](https://about.zhipin.com/agreement?id=registerprotocol) 和 [前程无忧](https://www.51job.com/bo/service.php) 的用户协议均限制未经许可使用插件或第三方工具获取平台数据。请仅在取得所需许可的范围内使用。项目开源不代表平台授权，自动化操作可能导致账号受限。请勿绕过验证、群发骚扰或对外转售平台数据。

[安装和使用](docs/使用说明.md) · [隐私说明](PRIVACY.md) · [安全报告](SECURITY.md) · [更新日志](CHANGELOG.md)

![模拟岗位列表，展示分组选择、关键词和城市筛选](assets/queue.png)

## 下载与启动

1. 在本仓库 Releases 中下载 `JobDeliver-v1.0.0-windows-x64.zip` 和同名 `.sha256` 校验文件。源码归档不含 EXE。
2. 在下载目录执行 `Get-FileHash .\JobDeliver-v1.0.0-windows-x64.zip -Algorithm SHA256`，与校验文件核对。
3. 解压至个人可写的空文件夹，运行 `JobDeliver.exe`。默认控制台为 <http://127.0.0.1:8776>。
4. 需要扩展时，在 Edge 或 Chrome 的扩展管理页开启开发者模式，加载 **EXE 旁自动生成的 extension 目录**。源码中的扩展没有本机配对文件。升级前请先备份并退出程序。

## 筛选与去重

| 情况 | 处理方式 |
| --- | --- |
| 同一岗位命中多个关键词或城市 | 只保留首次入库的组，后续命中不会重置原状态。未投岗位可补充届别信息 |
| 同一 BOSS 职位链接的查询参数变化 | 按问号前的链接去重。51job、智联的特定链接按岗位编号识别 |
| 岗位已投、暂缓或待核实 | 保留已有状态。删除岗位或清除已投历史会移除对应的去重依据 |
| 不同平台或岗位标识变化 | 可能作为新岗位入库，不按公司名和标题合并 |
| 每组采集上限为 50 | 每组对应一个城市和关键词。重复项可能占用额度，实际新增可少于 50 |
| 选择 2028 届 | 排除明确限定更早届别的岗位。未写明届别、只写优先或欢迎的岗位仍会保留 |

状态和毕业届别单选，城市与关键词多选。分组支持全选、折叠和记忆状态。投递筛选结果会包含折叠组，请在确认框核对数量。遇到“待核实”先查看平台记录，避免重复发送。

![使用示例配置的控制台](assets/console.png)

## 平台和验证范围

BOSS 直聘是主要适配平台，支持投递前检查、首次和继续沟通、招呼语及图片发送结果核对。程序不会根据职位自动选择多份附件简历。猎聘、实习僧、前程无忧、智联招聘、牛客网保留对应适配代码。招聘页面可能随时变化，岗位是否符合条件、是否送达请以平台记录为准。

发行检查覆盖本地安装和覆盖升级、扩展配对、模拟岗位界面、数据库去重、届别筛选和模拟沟通。未用六个平台的真实账号逐一验证端到端投递。截图使用虚构数据。

## 从源码构建

需要 Windows x64、Rust stable MSVC、Visual Studio C++ 构建工具。打包另需 Python 3.11+ 和 Node.js 22+。

```powershell
cargo test --locked --release
node tests/graduation.cjs
python scripts/package.py
```

脚本会重映射编译路径，生成依赖许可说明，检查版本和 ZIP 文件清单，执行临时目录安装与升级测试，并将压缩包和校验文件放入 `dist/`。调试可运行 `cargo build --release --locked`，编译产物位于 `target/release/boss-deliver.exe`。

可选界面测试需安装 Python Playwright 和 Microsoft Edge。运行 `python tests/ui.py` 测试模拟数据，或 `python tests/installation.py dist/JobDeliver-v1.0.0-windows-x64.zip --edge` 测试本地扩展。发布流程见 [维护说明](docs/维护说明.md)。

## 来源与许可证

基于 [INGLSH/jobs_autoDeliver v0.4.4](https://github.com/INGLSH/jobs_autoDeliver/tree/v0.4.4) 二次开发。感谢原作者 INGLSH。保留原作者版权及 [MIT 许可证](LICENSE)。第三方依赖适用各自的许可，Windows 发行包附带 NOTICE.txt。各平台名称和商标归其权利人所有，本项目与招聘平台无隶属关系。
