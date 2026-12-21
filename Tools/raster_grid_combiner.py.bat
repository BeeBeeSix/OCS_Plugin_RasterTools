@echo off
setlocal enabledelayedexpansion

echo ========================================================
echo  OSGeo4W / QGIS Raster Grid Combiner Launcher (PyQt)
echo ========================================================

set "OSGEO4W_ROOT="
if exist "C:\OSGeo4W\OSGeo4W.bat" (
    set "OSGEO4W_ROOT=C:\OSGeo4W"
) else if exist "C:\OSGeo4W64\OSGeo4W.bat" (
    set "OSGEO4W_ROOT=C:\OSGeo4W64"
) else (
    for /d %%D in ("C:\Program Files\QGIS *") do (
        if exist "%%D\OSGeo4W.bat" set "OSGEO4W_ROOT=%%D"
    )
)

if "%OSGEO4W_ROOT%"=="" (
    echo [ERROR] Could not find an OSGeo4W or QGIS installation.
    pause
    exit /b 1
)

call "%OSGEO4W_ROOT%\bin\o4w_env.bat"

if exist "%OSGEO4W_ROOT%\apps\Qt6\bin" (
    set "PATH=%OSGEO4W_ROOT%\apps\Qt6\bin;%PATH%"
    set "QT_PLUGIN_PATH=%OSGEO4W_ROOT%\apps\Qt6\plugins"
    set "QT_QPA_PLATFORM_PLUGIN_PATH=%OSGEO4W_ROOT%\apps\Qt6\plugins\platforms"
) else if exist "%OSGEO4W_ROOT%\apps\Qt5\bin" (
    set "PATH=%OSGEO4W_ROOT%\apps\Qt5\bin;%PATH%"
    set "QT_PLUGIN_PATH=%OSGEO4W_ROOT%\apps\Qt5\plugins"
    set "QT_QPA_PLATFORM_PLUGIN_PATH=%OSGEO4W_ROOT%\apps\Qt5\plugins\platforms"
)

set "SCRIPT_PATH=%~dp0raster_grid_combiner.py"
if not exist "%SCRIPT_PATH%" (
    echo [ERROR] Could not find "raster_grid_combiner.py" next to this batch file.
    pause
    exit /b 1
)

python "%SCRIPT_PATH%"
if %errorlevel% neq 0 pause
endlocal
