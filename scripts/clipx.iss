; clipx Inno Setup（便携 Data/ 与 exe 同级）
; 先 cargo build -p clipx-app --release，再：
;   iscc /DAppVersion=0.16.10 /DPublishDir=..\target\release scripts\clipx.iss
; AppVersion 可以带 SemVer 预发布后缀（开发树用 -dev，非正式发版）。
; Windows 文件版本（VersionInfoVersion）只能是 x.y.z.w 数字。

#ifndef AppVersion
  #define AppVersion "0.16.10"
#endif
#ifndef VersionInfoVersion
  #define VersionInfoVersion "0.16.10.0"
#endif
#ifndef PublishDir
  #define PublishDir "..\target\release"
#endif
; 仓库内自带（CI 打包）；本机旧路径是 ../clipboard 的 WPF 产物
#ifndef DllDir
  #define DllDir "..\native\ShellNavigate"
#endif

[Setup]
AppId={{A7C3E1B2-4D5F-6A78-9B0C-1D2E3F4A5B6C}
AppName=clipx
AppVersion={#AppVersion}
AppVerName=clipx {#AppVersion}
VersionInfoVersion={#VersionInfoVersion}
VersionInfoProductVersion={#AppVersion}
AppPublisher=clipx
AppPublisherURL=https://chaojimct.github.io/clipx/
AppSupportURL=https://github.com/chaojimct/clipx
DefaultDirName={localappdata}\clipx
DefaultGroupName=clipx
DisableProgramGroupPage=yes
OutputBaseFilename=clipx-{#AppVersion}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=lowest
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=force
; 自家单实例互斥体（见 main.rs ensure_single_instance）：安装前自动处理正在跑的 clipx，
; 不靠用户手动退托盘。注意它管不了「注入到别家对话框里」的 DLL，那是 restartreplace 的活。
AppMutex=clipx-single-instance
UninstallDisplayIcon={app}\clipx.exe
; 安装器 / 控制面板「应用」列表 / 安装向导窗口的图标。
; 之前没写这一项，安装包自己就是一张白纸图标（2026-12-28 用户报「没有图标」）。
SetupIconFile=..\crates\clipx-app\assets\clipboard.ico
MinVersion=10.0

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "runonstartup"; Description: "开机自动启动"; GroupDescription: "其他选项:"

[Dirs]
Name: "{app}\Data"

[Files]
Source: "{#PublishDir}\clipx.exe"; DestDir: "{app}"; Flags: ignoreversion restartreplace
; ShellNavigate / 信标 DLL 会被注入到资源管理器与各类「打开/保存」对话框进程里：
; Restart Manager 关不掉这些宿主（关了等于杀用户应用），不加 restartreplace 就报
; "DeleteFile failed; code 5" 硬错。加了之后占着就转重启后替换，用户最多重启一次。
Source: "{#DllDir}\x64\Release\ClipboardXShellNavigate.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist restartreplace uninsrestartdelete
Source: "{#DllDir}\Win32\Release\ClipboardXShellNavigate32.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist restartreplace uninsrestartdelete
; TSF 光标信标 DLL：单独构建（cargo build -p clipx-tsf --release），产物名 clipx_caret_beacon.dll
Source: "{#PublishDir}\clipx_caret_beacon.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist restartreplace uninsrestartdelete
; x86 信标：32 位宿主（企业微信 / WPS / 腾讯会议…）由 x64 clipx 注入它、
; 再由 DLL 在宿主进程内自装 WH_GETMESSAGE 钩子（跨位数装钩子是不可能的）。
Source: "{#PublishDir}\clipx_caret_beacon32.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist restartreplace uninsrestartdelete
; 资源管理器预览窗格处理器 DLL（IPreviewHandler；设置 → 插件 → 预览窗格 启用时注册）：
; 会被资源管理器加载，升级时同样可能被占用，带 restartreplace。
Source: "{#PublishDir}\clipx_preview_handler.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist restartreplace uninsrestartdelete
; onnxruntime 运行库（精度 OCR 运行时必需；模型按需下到 Data/ocr-models）。
; 由 release workflow 从 ort 下载缓存落盘（copy-dylibs 在 CI 上被占位跳过，见其注释）。
; onnxruntime.dll 行是前瞻：当前 dist（静态链接版）只有 DirectML.dll；
; 未来 dist 若改出共享 onnxruntime.dll，这行自动生效（skipifsourcedoesntexist）。
Source: "{#PublishDir}\DirectML.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist restartreplace uninsrestartdelete
Source: "{#PublishDir}\onnxruntime.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist restartreplace uninsrestartdelete

[Icons]
; IconFilename 显式指到 exe：exe 现在自带图标资源（build.rs 编进去），
; 快捷方式不再退化成空白图标。
Name: "{group}\clipx"; Filename: "{app}\clipx.exe"; IconFilename: "{app}\clipx.exe"
Name: "{group}\卸载 clipx"; Filename: "{uninstallexe}"
Name: "{autodesktop}\clipx"; Filename: "{app}\clipx.exe"; IconFilename: "{app}\clipx.exe"; Tasks: desktopicon

[Run]
; 静默安装（自动更新）也要启动新版本 → 去掉 skipifsilent，实现"更新后自动重启"。
; 安装目录在 %LocalAppData% + PrivilegesRequired=lowest，静默装无 UAC。
Filename: "{app}\clipx.exe"; Description: "启动 clipx"; Flags: nowait postinstall

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "clipx"; ValueData: """{app}\clipx.exe"""; Tasks: runonstartup; Flags: uninsdeletevalue

[UninstallRun]
Filename: "taskkill"; Parameters: "/f /im clipx.exe"; Flags: runhidden; RunOnceId: "KillClipx"

[Code]
// 安装前尽力清掉自家进程（AppMutex / CloseApplications 的补充：提权实例与 WPF
// 遗留进程可能不在 Restart Manager 视野里）。只杀自家两个进程名，不碰宿主应用；
// 宿主（资源管理器/对话框）占着的 DLL 由 restartreplace 转重启后替换。
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Exec('taskkill', '/f /im clipx.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill', '/f /im ClipboardX-filejump.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;
