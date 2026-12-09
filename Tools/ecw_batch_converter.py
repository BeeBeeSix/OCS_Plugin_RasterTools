import json
import math
import os
import subprocess
import sys

if os.name == "nt" and hasattr(os, "add_dll_directory"):
    o4w_root = os.environ.get("OSGEO4W_ROOT", "")
    for sub in (r"bin", r"apps\Qt6\bin", r"apps\Qt5\bin"):
        dll_dir = os.path.join(o4w_root, sub)
        if os.path.isdir(dll_dir):
            os.add_dll_directory(dll_dir)

try:
    from PyQt6.QtCore import QThread, pyqtSignal
    from PyQt6.QtGui import QFont
    from PyQt6.QtWidgets import (
        QApplication, QCheckBox, QComboBox, QFileDialog, QGridLayout,
        QGroupBox, QHBoxLayout, QLabel, QLineEdit, QMessageBox,
        QProgressBar, QPushButton, QSpinBox, QTextEdit, QVBoxLayout, QWidget,
    )
    QT_VER = 6
except ImportError:
    from PyQt5.QtCore import QThread, pyqtSignal
    from PyQt5.QtGui import QFont
    from PyQt5.QtWidgets import (
        QApplication, QCheckBox, QComboBox, QFileDialog, QGridLayout,
        QGroupBox, QHBoxLayout, QLabel, QLineEdit, QMessageBox,
        QProgressBar, QPushButton, QTextEdit, QVBoxLayout, QWidget,
    )
    QT_VER = 5


class ConversionWorker(QThread):
    log_signal = pyqtSignal(str)
    progress_signal = pyqtSignal(int)
    finished_signal = pyqtSignal(int, int)

    def __init__(self, ecw_files, in_dir, out_dir, fmt, profile, worldfile, target_epsg, split_tiles, max_tile_px):
        super().__init__()
        self.ecw_files = ecw_files
        self.in_dir = in_dir
        self.out_dir = out_dir
        self.fmt = fmt
        self.profile = profile
        self.worldfile = worldfile
        self.target_epsg = target_epsg.strip()
        self.split_tiles = split_tiles
        self.max_tile_px = max_tile_px
        self.cancel_requested = False

    def request_cancel(self):
        self.cancel_requested = True

    def build_gdal_command(self, in_path, out_path, srcwin=None):
        use_warp = bool(self.target_epsg)
        cmd = ["gdalwarp", "-overwrite", "-multi", "-wo", "NUM_THREADS=ALL_CPUS", "-r", "bilinear"] if use_warp else ["gdal_translate"]

        if use_warp:
            srs = self.target_epsg if ":" in self.target_epsg else f"EPSG:{self.target_epsg}"
            cmd.extend(["-t_srs", srs])
        elif srcwin:
            cmd.extend(["-srcwin", str(srcwin[0]), str(srcwin[1]), str(srcwin[2]), str(srcwin[3])])

        if self.fmt == "GeoTIFF":
            if "Cloud Optimized" in self.profile:
                cmd.extend(["-of", "COG", "-co", "COMPRESS=JPEG", "-co", "QUALITY=85", "-co", "NUM_THREADS=ALL_CPUS"])
            elif "RGB Aerial" in self.profile:
                cmd.extend([
                    "-of", "GTiff", "-co", "COMPRESS=JPEG", "-co", "TILED=YES",
                    "-co", "PHOTOMETRIC=YCBCR", "-co", "JPEG_QUALITY=85",
                    "-co", "BIGTIFF=IF_SAFER", "-co", "NUM_THREADS=ALL_CPUS",
                ])
            else:
                cmd.extend([
                    "-of", "GTiff", "-co", "COMPRESS=DEFLATE", "-co", "PREDICTOR=2",
                    "-co", "TILED=YES", "-co", "BIGTIFF=IF_SAFER", "-co", "NUM_THREADS=ALL_CPUS",
                ])
        else:
            cmd.extend([
                "-of", "JP2OpenJPEG",
                "-co", "PROGRESSION=RLCP",
                "-co", "PROFILE=PROFILE_1",
                "-co", "NUM_THREADS=ALL_CPUS",
            ])
            if "Quality 25%" in self.profile:
                cmd.extend(["-co", "QUALITY=25", "-co", "REVERSIBLE=NO"])
            elif "Quality 50%" in self.profile:
                cmd.extend(["-co", "QUALITY=50", "-co", "REVERSIBLE=NO"])
            else:
                cmd.extend(["-co", "REVERSIBLE=YES"])

        cmd.extend([in_path, out_path])
        return cmd
    def get_raster_size(self, raster_path, startupinfo, gdal_env):
        info = subprocess.run(
            ["gdalinfo", "-json", "-noct", "-nomd", raster_path],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env
        )
        if info.returncode != 0:
            raise RuntimeError(f"gdalinfo failed: {info.stderr.strip()}")
        return json.loads(info.stdout)["size"]

    def build_overviews(self, tif_path, startupinfo, gdal_env):
        if "Cloud Optimized" in self.profile:
            return
        comp = "JPEG" if "RGB Aerial" in self.profile else "DEFLATE"
        cmd = [
            "gdaladdo", "-r", "average",
            "--config", "COMPRESS_OVERVIEW", comp,
            "--config", "INTERLEAVE_OVERVIEW", "PIXEL",
            tif_path, "2", "4", "8", "16", "32",
        ]
        if comp == "JPEG":
            cmd.extend(["--config", "PHOTOMETRIC_OVERVIEW", "YCBCR"])
        subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env)

    def write_worldfile(self, raster_path, startupinfo, gdal_env):
        info = subprocess.run(
            ["gdalinfo", "-json", "-noct", "-nomd", raster_path],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env
        )
        if info.returncode != 0:
            raise RuntimeError(f"gdalinfo failed: {info.stderr.strip()}")
        gt = json.loads(info.stdout)["geoTransform"]
        x_center = gt[0] + (gt[1] / 2.0) + (gt[2] / 2.0)
        y_center = gt[3] + (gt[4] / 2.0) + (gt[5] / 2.0)
        wf_ext = ".tfw" if self.fmt == "GeoTIFF" else ".j2w"
        wf_path = os.path.splitext(raster_path)[0] + wf_ext
        with open(wf_path, "w", encoding="utf-8") as f:
            f.write(f"{gt[1]:.10f}\n{gt[4]:.10f}\n{gt[2]:.10f}\n{gt[5]:.10f}\n{x_center:.10f}\n{y_center:.10f}\n")

    def finalize_output(self, out_path, startupinfo, gdal_env):
        if self.fmt == "GeoTIFF":
            self.build_overviews(out_path, startupinfo, gdal_env)
        if self.worldfile:
            self.write_worldfile(out_path, startupinfo, gdal_env)

    def convert_single(self, in_path, base_out, ext, startupinfo, gdal_env):
        w, h = self.get_raster_size(in_path, startupinfo, gdal_env)
        if not self.split_tiles or (w <= self.max_tile_px and h <= self.max_tile_px):
            out_path = base_out + ext
            res = subprocess.run(self.build_gdal_command(in_path, out_path), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env)
            if res.returncode != 0:
                raise RuntimeError(res.stderr.strip())
            self.finalize_output(out_path, startupinfo, gdal_env)
            return 1

        cols = math.ceil(w / self.max_tile_px)
        rows = math.ceil(h / self.max_tile_px)
        self.log_signal.emit(f"  Splitting {w}x{h}px into {cols}x{rows} grid ({cols * rows} tiles)...")
        src_path = in_path
        tmp_vrt = None
        if self.target_epsg:
            tmp_vrt = base_out + "_tmp_reproj.vrt"
            srs = self.target_epsg if ":" in self.target_epsg else f"EPSG:{self.target_epsg}"
            subprocess.run(["gdalwarp", "-of", "VRT", "-t_srs", srs, "-r", "bilinear", in_path, tmp_vrt], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env, check=True)
            src_path = tmp_vrt
            w, h = self.get_raster_size(src_path, startupinfo, gdal_env)
            cols, rows = math.ceil(w / self.max_tile_px), math.ceil(h / self.max_tile_px)

        tiles_made = 0
        try:
            for r in range(rows):
                for c in range(cols):
                    if self.cancel_requested:
                        return tiles_made
                    xoff, yoff = c * self.max_tile_px, r * self.max_tile_px
                    tw, th = min(self.max_tile_px, w - xoff), min(self.max_tile_px, h - yoff)
                    tile_out = f"{base_out}_r{r + 1:02d}_c{c + 1:02d}{ext}"
                    saved_epsg, self.target_epsg = self.target_epsg, ""
                    cmd = self.build_gdal_command(src_path, tile_out, srcwin=(xoff, yoff, tw, th))
                    self.target_epsg = saved_epsg
                    res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env)
                    if res.returncode != 0:
                        raise RuntimeError(res.stderr.strip())
                    self.finalize_output(tile_out, startupinfo, gdal_env)
                    tiles_made += 1
        finally:
            if tmp_vrt and os.path.exists(tmp_vrt):
                os.remove(tmp_vrt)
        return tiles_made

    def run(self):
        ext = ".tif" if self.fmt == "GeoTIFF" else ".jp2"
        success_count = 0
        total = len(self.ecw_files)
        startupinfo = subprocess.STARTUPINFO() if os.name == "nt" else None
        if startupinfo:
            startupinfo.dwFlags |= subprocess.STARTF_USESHOWWINDOW

        gdal_env = os.environ.copy()
        gdal_env["GDAL_PAM_ENABLED"] = "NO"

        for idx, in_path in enumerate(self.ecw_files, 1):
            if self.cancel_requested:
                self.log_signal.emit("Batch conversion cancelled by user.")
                break
            rel_path = os.path.relpath(in_path, self.in_dir)
            base_out = os.path.join(self.out_dir, os.path.splitext(rel_path)[0])
            os.makedirs(os.path.dirname(base_out), exist_ok=True)
            self.log_signal.emit(f"[{idx}/{total}] Processing: {rel_path}")
            try:
                count = self.convert_single(in_path, base_out, ext, startupinfo, gdal_env)
                if count > 1:
                    self.log_signal.emit(f"  Created {count} tiles.")
                success_count += 1
            except Exception as e:
                self.log_signal.emit(f"  ERROR on {rel_path}: {str(e)}")
            self.progress_signal.emit(idx)

        self.finished_signal.emit(success_count, total)
class ECWConverterWindow(QWidget):
    def __init__(self):
        super().__init__()
        self.setWindowTitle(f"ECW Batch Converter (GDAL / PyQt{QT_VER})")
        self.resize(660, 570)
        self.worker = None
        self.setup_ui()

    def setup_ui(self):
        main_layout = QVBoxLayout(self)

        # --- Directories Group ---
        dir_group = QGroupBox("Directories")
        dir_layout = QGridLayout()

        dir_layout.addWidget(QLabel("Input Folder (ECW):"), 0, 0)
        self.in_edit = QLineEdit()
        dir_layout.addWidget(self.in_edit, 0, 1)
        in_btn = QPushButton("Browse...")
        in_btn.clicked.connect(self.browse_in)
        dir_layout.addWidget(in_btn, 0, 2)

        dir_layout.addWidget(QLabel("Output Folder:"), 1, 0)
        self.out_edit = QLineEdit()
        dir_layout.addWidget(self.out_edit, 1, 1)
        out_btn = QPushButton("Browse...")
        out_btn.clicked.connect(self.browse_out)
        dir_layout.addWidget(out_btn, 1, 2)

        dir_group.setLayout(dir_layout)
        main_layout.addWidget(dir_group)

        # --- Conversion & Spatial Settings Group ---
        opts_group = QGroupBox("Conversion, Spatial & CAD Tiling Settings")
        opts_layout = QGridLayout()

        opts_layout.addWidget(QLabel("Output Format:"), 0, 0)
        self.format_combo = QComboBox()
        self.format_combo.addItems(["GeoTIFF", "JP2"])
        self.format_combo.currentTextChanged.connect(self.on_format_change)
        opts_layout.addWidget(self.format_combo, 0, 1)

        opts_layout.addWidget(QLabel("Compression Profile:"), 1, 0)
        self.profile_combo = QComboBox()
        opts_layout.addWidget(self.profile_combo, 1, 1)

        opts_layout.addWidget(QLabel("Target EPSG (Optional):"), 2, 0)
        self.epsg_edit = QLineEdit()
        self.epsg_edit.setPlaceholderText("Leave blank to keep source CRS (e.g., 2193)")
        opts_layout.addWidget(self.epsg_edit, 2, 1)

        self.worldfile_chk = QCheckBox("Generate external World File (.tfw / .j2w)")
        self.worldfile_chk.setChecked(True)
        opts_layout.addWidget(self.worldfile_chk, 3, 0, 1, 2)

        tile_row = QHBoxLayout()
        self.split_chk = QCheckBox("Split oversized rasters into grid tiles (Max px):")
        self.split_chk.setChecked(True)
        self.split_chk.toggled.connect(self.on_split_toggled)
        tile_row.addWidget(self.split_chk)

        self.tile_spin = QSpinBox()
        self.tile_spin.setRange(1024, 32768)
        self.tile_spin.setSingleStep(1024)
        self.tile_spin.setValue(8192)
        self.tile_spin.setSuffix(" px")
        tile_row.addWidget(self.tile_spin)
        tile_row.addStretch()
        opts_layout.addLayout(tile_row, 4, 0, 1, 2)

        opts_layout.setColumnStretch(1, 1)
        opts_group.setLayout(opts_layout)
        main_layout.addWidget(opts_group)

        self.on_format_change(self.format_combo.currentText())

        # --- Controls & Progress ---
        ctrl_layout = QHBoxLayout()
        self.start_btn = QPushButton("Start Batch Conversion")
        self.start_btn.clicked.connect(self.start_conversion)
        ctrl_layout.addWidget(self.start_btn)

        self.cancel_btn = QPushButton("Cancel")
        self.cancel_btn.setEnabled(False)
        self.cancel_btn.clicked.connect(self.request_cancel)
        ctrl_layout.addWidget(self.cancel_btn)

        self.progress = QProgressBar()
        self.progress.setValue(0)
        ctrl_layout.addWidget(self.progress)

        main_layout.addLayout(ctrl_layout)

        # --- Log Output ---
        log_group = QGroupBox("Conversion Log")
        log_layout = QVBoxLayout()
        self.log_text = QTextEdit()
        self.log_text.setReadOnly(True)
        self.log_text.setFont(QFont("Consolas", 9))
        log_layout.addWidget(self.log_text)
        log_group.setLayout(log_layout)
        main_layout.addWidget(log_group)

    def on_split_toggled(self, checked):
        self.tile_spin.setEnabled(checked)

    def on_format_change(self, fmt):
        self.profile_combo.clear()
        if fmt == "GeoTIFF":
            self.profile_combo.addItems([
                "RGB Aerial (JPEG 85%, Tiled, YCbCr + Overviews)",
                "Cloud Optimized GeoTIFF (COG - JPEG 85%)",
                "Lossless (DEFLATE, Tiled + Overviews - Best for DEM/CAD)",
            ])
        else:
            self.profile_combo.addItems([
                "Lossy Standard (Quality 25%, RLCP, Profile 1)",
                "Lossy High Quality (Quality 50%, RLCP, Profile 1)",
                "Lossless (Reversible, RLCP, Profile 1)",
            ])

    def browse_in(self):
        folder = QFileDialog.getExistingDirectory(self, "Select Folder Containing ECW Files")
        if folder:
            self.in_edit.setText(folder)
            if not self.out_edit.text().strip():
                self.out_edit.setText(os.path.join(folder, "Converted"))

    def browse_out(self):
        folder = QFileDialog.getExistingDirectory(self, "Select Output Folder")
        if folder:
            self.out_edit.setText(folder)

    def append_log(self, msg):
        self.log_text.append(msg)
    def start_conversion(self):
        in_dir = self.in_edit.text().strip()
        out_dir = self.out_edit.text().strip()

        if not in_dir or not os.path.isdir(in_dir):
            QMessageBox.critical(self, "Error", "Please select a valid input directory.")
            return
        if not out_dir:
            QMessageBox.critical(self, "Error", "Please select an output directory.")
            return

        ecw_files = []
        abs_out = os.path.abspath(out_dir)
        for root_dir, dirs, files in os.walk(in_dir):
            if os.path.abspath(root_dir).startswith(abs_out):
                continue
            for f in files:
                if f.lower().endswith(".ecw"):
                    ecw_files.append(os.path.join(root_dir, f))

        if not ecw_files:
            QMessageBox.information(self, "No Files", "No .ecw files were found in the selected input folder.")
            return

        os.makedirs(out_dir, exist_ok=True)

        target_epsg = self.epsg_edit.text().strip()
        worldfile = self.worldfile_chk.isChecked()
        split_tiles = self.split_chk.isChecked()
        max_tile_px = self.tile_spin.value()

        self.start_btn.setEnabled(False)
        self.cancel_btn.setEnabled(True)
        self.progress.setMaximum(len(ecw_files))
        self.progress.setValue(0)

        mode_info = f" | Reproject: {target_epsg}" if target_epsg else ""
        wf_info = " | WorldFile: ON" if worldfile else ""
        tile_info = f" | MaxTile: {max_tile_px}px" if split_tiles else ""
        self.append_log(f"Found {len(ecw_files)} ECW file(s){mode_info}{wf_info}{tile_info}. Starting...")

        self.worker = ConversionWorker(
            ecw_files,
            in_dir,
            out_dir,
            self.format_combo.currentText(),
            self.profile_combo.currentText(),
            worldfile,
            target_epsg,
            split_tiles,
            max_tile_px,
        )
        self.worker.log_signal.connect(self.append_log)
        self.worker.progress_signal.connect(self.progress.setValue)
        self.worker.finished_signal.connect(self.on_finished)
        self.worker.start()

    def request_cancel(self):
        if self.worker:
            self.worker.request_cancel()
            self.cancel_btn.setEnabled(False)
            self.append_log("Cancelling after current file finishes...")

    def on_finished(self, success_count, total):
        self.append_log(f"Done. Successfully converted {success_count} of {total} file(s).")
        self.start_btn.setEnabled(True)
        self.cancel_btn.setEnabled(False)
        self.worker = None


if __name__ == "__main__":
    app = QApplication.instance()
    standalone = app is None
    if standalone:
        app = QApplication(sys.argv)

    window = ECWConverterWindow()
    window.show()

    if standalone:
        exec_fn = getattr(app, "exec", getattr(app, "exec_", None))
        sys.exit(exec_fn())
