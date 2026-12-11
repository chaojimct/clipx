@echo off
rem ============================================================================
rem  clipx TSF 光标信标 —— 路线甲注册脚本（已退役）
rem
rem  为什么退役：
rem    把信标注册成键盘类 TSF TIP 后，它会出现在 Win+Space 输入法列表里。
rem    用户一旦误选它，宿主进程就没有真正的输入法（信标只观察、不产字）；
rem    更早的 DLL 版本还会写 keyboard openclose=0，DLL 缺失/宿主被强杀时
rem    会把该应用的输入法永久卡在英文直通态（打不出中文，切换也无效）。
rem
rem  正常路径（路线乙 / DLL 注入）**不需要任何注册**，也不会碰输入法。
rem
rem  本脚本现在只做一件事：提示你清理历史遗留注册。
rem    清理：右键 scripts\unregister_beacon_hklm.bat -> 以管理员身份运行
rem ============================================================================
setlocal

echo.
echo [RETIRED] 信标不再注册成 TSF TIP / 输入法。
echo.
echo   正常使用不需要本脚本；clipx 通过 DLL 注入读取光标，不碰输入法。
echo   如果你的机器以前注册过（Win+Space 里能看到 "clipx 光标信标"
echo   或 "CaretBeacon Spike"），请右键以管理员身份运行：
echo.
echo       scripts\unregister_beacon_hklm.bat
echo.
echo   然后重启出现输入法异常的应用（旧 DLL 仍驻留在进程里）。
echo.
pause
exit /b 0
