@echo off
setlocal enabledelayedexpansion

echo ========================================================
echo  OSGeo4W / QGIS ECW Batch Converter Launcher (PyQt)
echo ========================================================

:: 1. Locate OSGeo4W root directory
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

echo [1/4] Found environment at: "%OSGEO4W_ROOT%"

:: 2. Initialize OSGeo4W environment
call "%OSGEO4W_ROOT%\bin\o4w_env.bat"

:: 3. Configure Qt6 / Qt5 DLL and plugin paths
if exist "%OSGEO4W_ROOT%\apps\Qt6\bin" (
    set "PATH=%OSGEO4W_ROOT%\apps\Qt6\bin;%PATH%"
    set "QT_PLUGIN_PATH=%OSGEO4W_ROOT%\apps\Qt6\plugins"
    set "QT_QPA_PLATFORM_PLUGIN_PATH=%OSGEO4W_ROOT%\apps\Qt6\plugins\platforms"
) else if exist "%OSGEO4W_ROOT%\apps\Qt5\bin" (
    set "PATH=%OSGEO4W_ROOT%\apps\Qt5\bin;%PATH%"
    set "QT_PLUGIN_PATH=%OSGEO4W_ROOT%\apps\Qt5\plugins"
    set "QT_QPA_PLATFORM_PLUGIN_PATH=%OSGEO4W_ROOT%\apps\Qt5\plugins\platforms"
)

:: 4. Verify PyQt C++ bindings (QtCore) actually load
echo [2/4] Checking Python PyQt GUI support...
python -c "from PyQt6.QtCore import Qt" >nul 2>&1 || python -c "from PyQt5.QtCore import Qt" >nul 2>&1
if %errorlevel% neq 0 (
    echo [ERROR] PyQt QtCore DLLs failed to load.
    pause
    exit /b 1
)
echo [OK] PyQt is ready.

:: 5. Check if GDAL supports ECW; if not, install gdal-ecw
echo [3/4] Checking GDAL ECW driver support...
gdalinfo --formats | findstr /I "ECW" >nul 2>&1

if %errorlevel% neq 0 (
    echo [INFO] ECW driver not detected. Attempting to install 'gdal-ecw'...
    set "SETUP_EXE=%OSGEO4W_ROOT%\bin\osgeo4w-setup.exe"
    if not exist "!SETUP_EXE!" set "SETUP_EXE=%OSGEO4W_ROOT%\osgeo4w-setup.exe"

    if exist "!SETUP_EXE!" (
        "!SETUP_EXE!" -q -k -A -R "%OSGEO4W_ROOT%" -P gdal-ecw
        gdalinfo --formats | findstr /I "ECW" >nul 2>&1
        if !errorlevel! neq 0 (
            echo [ERROR] Failed to verify ECW support. Run OSGeo4W Setup as Admin and select 'gdal-ecw'.
            pause
            exit /b 1
        )
        echo [OK] gdal-ecw installed successfully.
    ) else (
        echo [ERROR] ECW driver missing and osgeo4w-setup.exe not found.
        pause
        exit /b 1
    )
) else (
    echo [OK] GDAL ECW driver is ready.
)

:: 6. Launch the Python GUI script
echo [4/4] Launching ECW Batch Converter GUI...
set "SCRIPT_PATH=%~dp0ecw_batch_converter.py"

if not exist "%SCRIPT_PATH%" (
    echo [ERROR] Could not find "ecw_batch_converter.py" next to this batch file.
    pause
    exit /b 1
)

python "%SCRIPT_PATH%"

if %errorlevel% neq 0 (
    echo [ERROR] The Python script exited with an error.
    pause
)

endlocal
