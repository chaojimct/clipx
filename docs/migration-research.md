# 老版 WPF ClipboardX 历史导入说明（归档）

> 状态：归档 · 2026-12-21 · 对应 **v0.10.46**。

老版 Windows ClipboardX（WPF）仅作为历史兼容来源，不再是规格基线或路线重点：

- clipx 首次启动会在后台尝试发现老版 `Data/clipboard_history.db` 并分批幂等导入（按 `content_hash` 去重），保留时间、图片、OCR 文本与容量设置，写入 `Data/.wpf-import.json` 后不再自动触发。
- 需要手动重跑时执行：`clipx --import-wpf <clipboard_history.db>`。
- 老版程序与历史数据的清理由用户自行决定；clipx 不依赖老版运行，也不维护老版更新通道迁移方案。

早期关于老版更新器资产约束与迁移路径的调研已归档，不再代表当前实现。