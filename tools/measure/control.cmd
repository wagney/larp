@echo off
setlocal EnableExtensions EnableDelayedExpansion
:: ============================================================================
:: control.cmd - default control launcher for larp measurements (Porto task M26;
:: adapted from moesuito-dev/victory-native tools/measure/control.cmd at commit
:: de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and
:: victory-native contributors).
::
:: Series X baseline with hardware ray tracing on and frame generation off
:: (ADR 0004, ADR 0051, ADR 0052). auto-run.ps1 starts it when no -Bat is given
:: and passes machine paths from harness.psd1 through the environment:
::   HARNESS_BINARY          larp.exe to run (keep the executable name constant)
::   HARNESS_GAME            path to the user's own title executable
::   HARNESS_LOGS            directory for log01.txt, log02.txt, ...
::   HARNESS_CACHE_DIR       explicit LARP_CACHE_DIR (required; never fall back to %LOCALAPPDATA%)
::   HARNESS_DATA_DIR        explicit LARP_DATA_DIR (required; parent of DataDir, never %LOCALAPPDATA%)
::   HARNESS_WORKDIR         working directory (default: repository root)
::   HARNESS_SHADER_REPLACE  optional override for LARP_SHADER_REPLACE
::   HARNESS_FSR_PATH        optional override for LARP_FSR_PATH (required when LARP_UPSCALER=fsr)
::   HARNESS_DLSS_PATH       optional override for LARP_DLSS_PATH
::   HARNESS_FRAME_RATE      the game's frame limit (default 60, ADR 0054): 30, 40, 60, 120 or 240
::   HARNESS_REFLEX          NVIDIA Reflex (default off): off, on or boost
::   HARNESS_SHA             git SHA of the fork build, for the log header
::   HARNESS_NOTE            note line for the log header
::   HARNESS_CONSOLE         series-x (default) or series-s
::   HARNESS_SWITCHES        arm switches: "LARP_X=1;LARP_Y=0"
::
:: Never run as Administrator: GPU drivers keep a separate shader cache under elevation.
:: ============================================================================

net session >nul 2>&1
if %errorlevel%==0 (
    echo [WARNING] Running as Administrator: close it and run normally, or the driver's shader cache goes cold.
    exit /b 1
)
for %%V in (HARNESS_BINARY HARNESS_GAME HARNESS_LOGS HARNESS_CACHE_DIR HARNESS_DATA_DIR) do (
    if not defined %%V (
        echo [ERROR] %%V is not set: run this through auto-run.ps1, or set it first.
        exit /b 1
    )
)
if defined LOCALAPPDATA call :reject_localappdata HARNESS_CACHE_DIR "%HARNESS_CACHE_DIR%"
if errorlevel 1 exit /b 1
if defined LOCALAPPDATA call :reject_localappdata HARNESS_DATA_DIR "%HARNESS_DATA_DIR%"
if errorlevel 1 exit /b 1
if not defined HARNESS_WORKDIR set "HARNESS_WORKDIR=%~dp0..\.."
if not defined HARNESS_SHA set "HARNESS_SHA=unknown"
if not defined HARNESS_NOTE set "HARNESS_NOTE=control (tools\measure\control.cmd)"
set "LARP_BUILD=release"
set "LARP_CONSOLE=series-x"
if /i "%HARNESS_CONSOLE%"=="series-s" set "LARP_CONSOLE=series-s"

:: Clear inherited LARP_* variables except runtime file/folder locations
for /f "delims==" %%V in ('set LARP_ 2^>nul') do (
    if /i not "%%V"=="LARP_BUILD" if /i not "%%V"=="LARP_CONSOLE" if /i not "%%V"=="LARP_GAME_DIR" if /i not "%%V"=="LARP_CACHE_DIR" if /i not "%%V"=="LARP_DATA_DIR" if /i not "%%V"=="LARP_SHADER_REPLACE" if /i not "%%V"=="LARP_BIN_DIR" if /i not "%%V"=="LARP_DLSS_PATH" if /i not "%%V"=="LARP_FSR_PATH" if /i not "%%V"=="LARP_DITTOSR_PATH" if /i not "%%V"=="LARP_SDL_PATH" if /i not "%%V"=="LARP_STREAMLINE_DIR" (
        set "%%V="
    )
)

:: Pin explicit cache and data folders (never fall back to %LOCALAPPDATA%\larp\)
set "LARP_CACHE_DIR=%HARNESS_CACHE_DIR%"
set "LARP_DATA_DIR=%HARNESS_DATA_DIR%"

:: Plain log output without ANSI escapes (porto#604 item 4)
set "NO_COLOR=1"

:: Baseline measurement condition (M26 Measurement Rules, ADR 0004):
:: Series X, 4K output, FSR performance (scale 0.5), 60 fps cap, FG off, Reflex off, English UI.
:: larp turns Reflex on by default; on an NVIDIA card it would pace frames beside larp's own clock,
:: so A/B rows pin it off (it switches itself off on AMD, where nvapi64.dll is absent).
:: Hardware ray tracing stays at Series X title default via the pinned settings.ini written by auto-run.ps1.
set "LARP_FRAME_GENERATION=off"
set "LARP_UPSCALER=fsr"
set "LARP_UPSCALER_SCALE=0.5"
set "LARP_RESOLUTION=3840x2160"
set "LARP_FRAME_RATE=60"
set "LARP_REFLEX=off"
set "LARP_LANGUAGE=en"
if defined HARNESS_FRAME_RATE set "LARP_FRAME_RATE=%HARNESS_FRAME_RATE%"
if defined HARNESS_REFLEX set "LARP_REFLEX=%HARNESS_REFLEX%"
if defined HARNESS_SHADER_REPLACE set "LARP_SHADER_REPLACE=%HARNESS_SHADER_REPLACE%"
if defined HARNESS_FSR_PATH set "LARP_FSR_PATH=%HARNESS_FSR_PATH%"
if defined HARNESS_DLSS_PATH set "LARP_DLSS_PATH=%HARNESS_DLSS_PATH%"

:: Apply arm switches on top of the control baseline
if defined HARNESS_SWITCHES call :set_switches
call :require_upscaler_ready
if errorlevel 1 exit /b 1
set "LARP_EXE=%HARNESS_BINARY%"

if not exist "%LARP_EXE%" ( echo [ERROR] larp.exe not found: "%LARP_EXE%" & exit /b 1 )
if not exist "%HARNESS_GAME%" ( echo [ERROR] title executable not found: "%HARNESS_GAME%" & exit /b 1 )
if not exist "%HARNESS_LOGS%" mkdir "%HARNESS_LOGS%"

:: Pick the next sequential log file (log01.txt, log02.txt, ...)
for /f "usebackq delims=" %%F in (`pwsh -NoProfile -Command "$n=1; while(Test-Path ('%HARNESS_LOGS%\log{0:D2}.txt' -f $n)){$n++}; ('%HARNESS_LOGS%\log{0:D2}.txt' -f $n)"`) do set "LOG_FILE=%%F"

(
    echo === RUN HEADER ===
    echo Timestamp : !DATE! !TIME!
    echo Note      : !HARNESS_NOTE!
    echo Build     : !LARP_BUILD!
    echo Console   : !LARP_CONSOLE!
    echo Git       : control@!HARNESS_SHA!
    echo Exe       : !HARNESS_GAME!
    echo --- Active LARP_* env ---
    set LARP_
    echo ==================
) > "!LOG_FILE!"

pushd "%HARNESS_WORKDIR%"
pwsh -NoProfile -Command "& '%LARP_EXE%' run '%HARNESS_GAME%' --execute --console '%LARP_CONSOLE%' 2>&1 | Tee-Object -FilePath '%LOG_FILE%' -Append; exit $LASTEXITCODE"
set "RC=%errorlevel%"
popd
exit /b %RC%

:set_switches
set "REST=%HARNESS_SWITCHES%"
:next_switch
if not defined REST exit /b 0
set "ONE="
for /f "tokens=1* delims=;" %%A in ("!REST!") do (
    set "ONE=%%A"
    set "REST=%%B"
)
if not defined ONE exit /b 0
set "!ONE!"
goto next_switch

:reject_localappdata
setlocal EnableDelayedExpansion
for %%I in ("%LOCALAPPDATA%") do set "_LAD=%%~fI"
if "!_LAD:~-1!"=="\" set "_LAD=!_LAD:~0,-1!"
for %%I in ("%~2") do set "_VAL=%%~fI"
if "!_VAL:~-1!"=="\" set "_VAL=!_VAL:~0,-1!"
if /i "!_VAL!"=="!_LAD!" (
    echo [ERROR] %~1 must not be under %%LOCALAPPDATA%% ^("!_VAL!"^): set an explicit folder outside %%LOCALAPPDATA%%.
    endlocal & exit /b 1
)
set "_PREFIX=!_LAD!\"
set "_N=0"
set "_TMP=!_PREFIX!"
:lad_len
if defined _TMP (
    set "_TMP=!_TMP:~1!"
    set /a _N+=1
    goto lad_len
)
call set "_HEAD=%%_VAL:~0,!_N!%%"
if /i "!_HEAD!"=="!_PREFIX!" (
    echo [ERROR] %~1 must not be under %%LOCALAPPDATA%% ^("!_VAL!"^): set an explicit folder outside %%LOCALAPPDATA%%.
    endlocal & exit /b 1
)
endlocal & exit /b 0

:require_upscaler_ready
if /i not "%LARP_UPSCALER%"=="fsr" if not "%LARP_UPSCALER%"=="2" exit /b 0
if not defined LARP_FSR_PATH (
    echo [ERROR] LARP_UPSCALER=%LARP_UPSCALER% requires LARP_FSR_PATH pointing to the folder containing amd_fidelityfx_loader_dx12.dll.
    exit /b 1
)
setlocal EnableDelayedExpansion
set "_FSR=%LARP_FSR_PATH%"
if "!_FSR:~-1!"=="\" set "_FSR=!_FSR:~0,-1!"
if not exist "!_FSR!\amd_fidelityfx_loader_dx12.dll" (
    echo [ERROR] amd_fidelityfx_loader_dx12.dll not found under LARP_FSR_PATH ^("!_FSR!"^); without it larp silently falls back to the title's own upscaler.
    endlocal & exit /b 1
)
endlocal & exit /b 0
