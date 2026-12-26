@echo off
echo %~1 %~2 %~3>>"%FAKE_LOG%"
if "%~1 %~2"=="root --global" echo %npm_config_prefix%\node_modules& exit /b 0
if "%~1 %~2"=="prefix --global" echo %npm_config_prefix%& exit /b 0
if not "%~1 %~2"=="install --global" exit /b 64
if defined FAKE_HANG ping -n 60 127.0.0.1 >nul& exit /b 1
if defined FAKE_FAILURE echo %FAKE_FAILURE%>&2& exit /b 1
mkdir "%npm_config_prefix%\node_modules\@example\acp"
copy /y "%FAKE_MANIFEST%" "%npm_config_prefix%\node_modules\@example\acp\package.json" >nul
echo @echo off>"%npm_config_prefix%\example-agent.cmd"
exit /b 0
