@echo off
setlocal EnableExtensions DisableDelayedExpansion
chcp 65001 >nul
"%~dp0bin\braid.exe" desktop
if errorlevel 1 (
    echo 启动失败，请查看上面的错误信息。已有配置与密钥请妥善保管。
    pause
    exit /b 1
)
