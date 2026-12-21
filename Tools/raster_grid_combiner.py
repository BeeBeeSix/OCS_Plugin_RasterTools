import json
import math
import os
import statistics
import subprocess
import sys
from datetime import datetime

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
        QProgressBar, QPushButton, QSpinBox, QTextEdit, QVBoxLayout, QWidget,
    )
    QT_VER = 5

class CombineWorker(QThread):
    log_signal = pyqtSignal(str)
    progress_signal = pyqtSignal(int)
    finished_signal = pyqtSignal(int, int)

    def __init__(self, raster_files, out_dir, cols_x, rows_y, fmt, profile, worldfile, target_epsg):
        super().__init__()
        self.raster_files = raster_files
        self.out_dir = out_dir
        self.cols_x = cols_x
        self.rows_y = rows_y
        self.fmt = fmt
        self.profile = profile
        self.worldfile = worldfile
        self.target_epsg = target_epsg.strip()
        self.cancel_requested = False

    def request_cancel(self):
        self.cancel_requested = True

    def inspect_tile(self, path, startupinfo, gdal_env):
        res = subprocess.run(
            ["gdalinfo", "-json", "-noct", "-nomd", path],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env
        )
        if res.returncode != 0:
            raise RuntimeError(f"gdalinfo failed on {os.path.basename(path)}: {res.stderr.strip()}")
        data = json.loads(res.stdout)
        corners = data["cornerCoordinates"]
        ul, lr = corners["upperLeft"], corners["lowerRight"]
        gt = data["geoTransform"]
        return {
            "path": path,
            "cx": (ul[0] + lr[0]) / 2.0,
            "cy": (ul[1] + lr[1]) / 2.0,
            "w": abs(lr[0] - ul[0]),
            "h": abs(ul[1] - lr[1]),
            "px_area": abs(gt[1] * gt[5]),
        }

    def group_spatial_blocks(self, tiles):
        if not tiles:
            return [], []
        tile_w = statistics.median(t["w"] for t in tiles)
        tile_h = statistics.median(t["h"] for t in tiles)
        min_cx = min(t["cx"] for t in tiles)
        max_cy = max(t["cy"] for t in tiles)

        cell_map = {}
        duplicates = []
        for t in tiles:
            col = round((t["cx"] - min_cx) / tile_w)
            row = round((max_cy - t["cy"]) / tile_h)
            existing = cell_map.get((row, col))
            if existing is None:
                cell_map[(row, col)] = t
            else:
                if t["px_area"] < existing["px_area"]:
                    duplicates.append((existing["path"], t["path"]))
                    cell_map[(row, col)] = t
                else:
                    duplicates.append((t["path"], existing["path"]))

        max_row = max(r for r, _ in cell_map)
        max_col = max(c for _, c in cell_map)

        groups = []
        for gr_start in range(0, max_row + 1, self.rows_y):
            for gc_start in range(0, max_col + 1, self.cols_x):
                block_paths = []
                for r in range(gr_start, gr_start + self.rows_y):
                    for c in range(gc_start, gc_start + self.cols_x):
                        if (r, c) in cell_map:
                            block_paths.append(cell_map[(r, c)]["path"])
                if block_paths:
                    groups.append((gr_start // self.rows_y + 1, gc_start // self.cols_x + 1, block_paths))
        return groups, duplicates
        
    def build_gdal_command(self, vrt_path, out_path):
        use_warp = bool(self.target_epsg)
        cmd = ["gdalwarp", "-overwrite", "-multi", "-wo", "NUM_THREADS=ALL_CPUS", "-r", "bilinear"] if use_warp else ["gdal_translate"]

        if use_warp:
            srs = self.target_epsg if ":" in self.target_epsg else f"EPSG:{self.target_epsg}"
            cmd.extend(["-t_srs", srs])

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
                "-of", "JP2OpenJPEG", "-co", "PROGRESSION=RLCP",
                "-co", "PROFILE=PROFILE_1", "-co", "NUM_THREADS=ALL_CPUS",
            ])
            if "Quality 25%" in self.profile:
                cmd.extend(["-co", "QUALITY=25", "-co", "REVERSIBLE=NO"])
            elif "Quality 50%" in self.profile:
                cmd.extend(["-co", "QUALITY=50", "-co", "REVERSIBLE=NO"])
            else:
                cmd.extend(["-co", "REVERSIBLE=YES"])

        cmd.extend([vrt_path, out_path])
        return cmd

    def finalize_output(self, out_path, startupinfo, gdal_env):
        if self.fmt == "GeoTIFF" and "Cloud Optimized" not in self.profile:
            comp = "JPEG" if "RGB Aerial" in self.profile else "DEFLATE"
            cmd = [
                "gdaladdo", "-r", "average", "--config", "COMPRESS_OVERVIEW", comp,
                "--config", "INTERLEAVE_OVERVIEW", "PIXEL", out_path, "2", "4", "8", "16", "32",
            ]
            if comp == "JPEG":
                cmd.extend(["--config", "PHOTOMETRIC_OVERVIEW", "YCBCR"])
            subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env)

        if self.worldfile:
            info = subprocess.run(
                ["gdalinfo", "-json", "-noct", "-nomd", out_path],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env
            )
            gt = json.loads(info.stdout)["geoTransform"]
            xc = gt[0] + (gt[1] / 2.0) + (gt[2] / 2.0)
            yc = gt[3] + (gt[4] / 2.0) + (gt[5] / 2.0)
            wf_path = os.path.splitext(out_path)[0] + (".tfw" if self.fmt == "GeoTIFF" else ".j2w")
            with open(wf_path, "w", encoding="utf-8") as f:
                f.write(f"{gt[1]:.10f}\n{gt[4]:.10f}\n{gt[2]:.10f}\n{gt[5]:.10f}\n{xc:.10f}\n{yc:.10f}\n")
      
    def run(self):
        ext = ".tif" if self.fmt == "GeoTIFF" else ".jp2"
        startupinfo = subprocess.STARTUPINFO() if os.name == "nt" else None
        if startupinfo:
            startupinfo.dwFlags |= subprocess.STARTF_USESHOWWINDOW

        gdal_env = os.environ.copy()
        gdal_env["GDAL_PAM_ENABLED"] = "NO"

        self.log_signal.emit(f"Inspecting spatial coordinates of {len(self.raster_files)} tiles...")
        try:
            tiles = [self.inspect_tile(p, startupinfo, gdal_env) for p in self.raster_files]
        except Exception as e:
            self.log_signal.emit(f"ERROR inspecting inputs: {e}")
            self.finished_signal.emit(0, 0)
            return

        groups, duplicates = self.group_spatial_blocks(tiles)
        if duplicates:
            self.log_signal.emit(f"WARNING: Skipped {len(duplicates)} overlapping duplicate tile(s) (see combine_log.txt).")

        total = len(groups)
        success, skipped = 0, 0
        expected_per_block = self.cols_x * self.rows_y
        log_path = os.path.join(self.out_dir, "combine_log.txt")

        with open(log_path, "w", encoding="utf-8", buffering=1) as log_f:
            log_f.write(f"Raster Grid Combine Log - {datetime.now().strftime('%Y-%m-%d %H:%M:%S')}\n")
            log_f.write(f"Grid Size: {self.cols_x} cols (X) x {self.rows_y} rows (Y) | Format: {self.fmt}\n")
            log_f.write("=" * 72 + "\n\n")
            if duplicates:
                log_f.write(f"DUPLICATES IGNORED ({len(duplicates)}):\n")
                for dup_path, kept_path in duplicates:
                    log_f.write(f"  [IGNORED] {os.path.basename(dup_path)}  (kept: {os.path.basename(kept_path)})\n")
                log_f.write("\n" + "-" * 72 + "\n\n")
            log_f.flush()

            for idx, (gr, gc, paths) in enumerate(groups, 1):
                if self.cancel_requested:
                    self.log_signal.emit("Combine cancelled by user.")
                    log_f.write("CANCELLED BY USER\n")
                    log_f.flush()
                    break

                out_name = f"Combined_r{gr:02d}_c{gc:02d}{ext}"
                if len(paths) <= 1:
                    single_name = os.path.basename(paths[0]) if paths else "none"
                    self.log_signal.emit(f"[{idx}/{total}] Skipping {out_name} (only 1 tile: {single_name})")
                    log_f.write(f"SKIPPED: {out_name}  [1/{expected_per_block} tile - single tile]\n  -- {single_name}\n\n")
                    log_f.flush()
                    skipped += 1
                    self.progress_signal.emit(idx)
                    continue

                vrt_path = os.path.join(self.out_dir, f"Combined_r{gr:02d}_c{gc:02d}_tmp.vrt")
                out_path = os.path.join(self.out_dir, out_name)
                status_note = f"{len(paths)}/{expected_per_block} tiles"
                self.log_signal.emit(f"[{idx}/{total}] {out_name} ({status_note})")
                log_f.write(f"OUTPUT: {out_name}  [{status_note}]\n")
                for p in paths:
                    log_f.write(f"  <- {os.path.basename(p)}\n")
                log_f.flush()

                try:
                    subprocess.run(["gdalbuildvrt", vrt_path] + paths, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env, check=True)
                    res = subprocess.run(self.build_gdal_command(vrt_path, out_path), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, startupinfo=startupinfo, env=gdal_env)
                    if res.returncode != 0:
                        raise RuntimeError(res.stderr.strip())
                    self.finalize_output(out_path, startupinfo, gdal_env)
                    log_f.write("  STATUS: OK\n\n")
                    success += 1
                except Exception as e:
                    self.log_signal.emit(f"  ERROR on {out_name}: {e}")
                    log_f.write(f"  STATUS: ERROR - {e}\n\n")
                finally:
                    log_f.flush()
                    if os.path.exists(vrt_path):
                        os.remove(vrt_path)
                self.progress_signal.emit(idx)

            log_f.write(f"SUMMARY: Created {success}, Skipped (single-tile) {skipped}, Duplicates ignored {len(duplicates)}, Total blocks {total}\n")
            log_f.flush()

        if skipped:
            self.log_signal.emit(f"Skipped {skipped} single-tile edge block(s).")
        self.finished_signal.emit(success, total - skipped)

#-PART3 
     
class RasterCombinerWindow(QWidget):
    def __init__(self):
        super().__init__()
        self.setWindowTitle(f"Raster Grid Combiner (GDAL / PyQt{QT_VER})")
        self.resize(670, 590)
        self.worker = None
        self.setup_ui()

    def setup_ui(self):
        main_layout = QVBoxLayout(self)

        # --- Directories Group ---
        dir_group = QGroupBox("Directories")
        dir_layout = QGridLayout()

        dir_layout.addWidget(QLabel("Input Folder:"), 0, 0)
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

        in_types_row = QHBoxLayout()
        in_types_row.addWidget(QLabel("Include Inputs:"))
        self.chk_jp2 = QCheckBox("JP2 (.jp2)")
        self.chk_jp2.setChecked(True)
        self.chk_tif = QCheckBox("GeoTIFF (.tif / .tiff)")
        self.chk_tif.setChecked(True)
        self.chk_ecw = QCheckBox("ECW (.ecw)")
        self.chk_ecw.setChecked(True)
        in_types_row.addWidget(self.chk_jp2)
        in_types_row.addWidget(self.chk_tif)
        in_types_row.addWidget(self.chk_ecw)
        self.chk_subfolders = QCheckBox("Include subfolders")
        self.chk_subfolders.setChecked(False)
        in_types_row.addWidget(self.chk_subfolders)
       
        in_types_row.addStretch()
        dir_layout.addLayout(in_types_row, 2, 0, 1, 3)

        dir_group.setLayout(dir_layout)
        main_layout.addWidget(dir_group)

        # --- Grid & Output Settings Group ---
        opts_group = QGroupBox("Grid Grouping & Output Settings")
        opts_layout = QGridLayout()

        grid_row = QHBoxLayout()
        grid_row.addWidget(QLabel("Combine Grid (Cols X × Rows Y):"))
        self.cols_spin = QSpinBox()
        self.cols_spin.setRange(1, 50)
        self.cols_spin.setValue(2)
        self.cols_spin.setSuffix(" cols (X)")
        grid_row.addWidget(self.cols_spin)

        grid_row.addWidget(QLabel("×"))
        self.rows_spin = QSpinBox()
        self.rows_spin.setRange(1, 50)
        self.rows_spin.setValue(2)
        self.rows_spin.setSuffix(" rows (Y)")
        grid_row.addWidget(self.rows_spin)
        grid_row.addStretch()
        opts_layout.addLayout(grid_row, 0, 0, 1, 2)

        opts_layout.addWidget(QLabel("Output Format:"), 1, 0)
        self.format_combo = QComboBox()
        self.format_combo.addItems(["GeoTIFF", "JP2"])
        self.format_combo.currentTextChanged.connect(self.on_format_change)
        opts_layout.addWidget(self.format_combo, 1, 1)

        opts_layout.addWidget(QLabel("Compression Profile:"), 2, 0)
        self.profile_combo = QComboBox()
        opts_layout.addWidget(self.profile_combo, 2, 1)

        opts_layout.addWidget(QLabel("Target EPSG (Optional):"), 3, 0)
        self.epsg_edit = QLineEdit()
        self.epsg_edit.setPlaceholderText("Leave blank to keep source CRS (e.g., 2193)")
        opts_layout.addWidget(self.epsg_edit, 3, 1)

        self.worldfile_chk = QCheckBox("Generate external World File (.tfw / .j2w)")
        self.worldfile_chk.setChecked(True)
        opts_layout.addWidget(self.worldfile_chk, 4, 0, 1, 2)

        opts_layout.setColumnStretch(1, 1)
        opts_group.setLayout(opts_layout)
        main_layout.addWidget(opts_group)

        self.on_format_change(self.format_combo.currentText())

        # --- Controls & Progress ---
        ctrl_layout = QHBoxLayout()
        self.start_btn = QPushButton("Start Grid Combine")
        self.start_btn.clicked.connect(self.start_combine)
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
        log_group = QGroupBox("Combine Log")
        log_layout = QVBoxLayout()
        self.log_text = QTextEdit()
        self.log_text.setReadOnly(True)
        self.log_text.setFont(QFont("Consolas", 9))
        log_layout.addWidget(self.log_text)
        log_group.setLayout(log_layout)
        main_layout.addWidget(log_group)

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
        folder = QFileDialog.getExistingDirectory(self, "Select Folder Containing Raster Tiles")
        if folder:
            self.in_edit.setText(folder)
            if not self.out_edit.text().strip():
                self.out_edit.setText(os.path.join(folder, "Combined"))

    def browse_out(self):
        folder = QFileDialog.getExistingDirectory(self, "Select Output Folder")
        if folder:
            self.out_edit.setText(folder)

    def append_log(self, msg):
        self.log_text.append(msg)
    def start_combine(self):
        in_dir = self.in_edit.text().strip()
        out_dir = self.out_edit.text().strip()

        if not in_dir or not os.path.isdir(in_dir):
            QMessageBox.critical(self, "Error", "Please select a valid input directory.")
            return
        if not out_dir:
            QMessageBox.critical(self, "Error", "Please select an output directory.")
            return

        allowed_exts = []
        if self.chk_jp2.isChecked():
            allowed_exts.append(".jp2")
        if self.chk_tif.isChecked():
            allowed_exts.extend([".tif", ".tiff"])
        if self.chk_ecw.isChecked():
            allowed_exts.append(".ecw")

        if not allowed_exts:
            QMessageBox.warning(self, "No Format Selected", "Select at least one input format (JP2, GeoTIFF, or ECW).")
            return

        raster_files = []
        abs_out = os.path.abspath(out_dir)
        if self.chk_subfolders.isChecked():
            for root_dir, dirs, files in os.walk(in_dir):
                if os.path.abspath(root_dir).startswith(abs_out):
                    continue
                for f in files:
                    if os.path.splitext(f)[1].lower() in allowed_exts:
                        raster_files.append(os.path.join(root_dir, f))
        else:
            for f in os.listdir(in_dir):
                full_p = os.path.join(in_dir, f)
                if os.path.isfile(full_p) and os.path.splitext(f)[1].lower() in allowed_exts:
                    raster_files.append(full_p)

        if not raster_files:
            QMessageBox.information(self, "No Files", "No matching raster files were found in the input folder.")
            return

        os.makedirs(out_dir, exist_ok=True)

        cols_x = self.cols_spin.value()
        rows_y = self.rows_spin.value()
        target_epsg = self.epsg_edit.text().strip()
        worldfile = self.worldfile_chk.isChecked()

        self.start_btn.setEnabled(False)
        self.cancel_btn.setEnabled(True)
        self.progress.setValue(0)
        self.append_log(f"Found {len(raster_files)} input file(s). Grouping into {cols_x}x{rows_y} blocks...")

        self.worker = CombineWorker(
            raster_files,
            out_dir,
            cols_x,
            rows_y,
            self.format_combo.currentText(),
            self.profile_combo.currentText(),
            worldfile,
            target_epsg,
        )
        self.worker.log_signal.connect(self.append_log)
        self.worker.progress_signal.connect(self.on_progress)
        self.worker.finished_signal.connect(self.on_finished)
        self.worker.start()

    def on_progress(self, val):
        if self.worker:
            total = math.ceil(len(self.worker.raster_files) / max(1, self.worker.cols_x * self.worker.rows_y))
            self.progress.setMaximum(max(val, total))
        self.progress.setValue(val)

    def request_cancel(self):
        if self.worker:
            self.worker.request_cancel()
            self.cancel_btn.setEnabled(False)
            self.append_log("Cancelling after current block finishes...")

    def on_finished(self, success_count, total):
        self.append_log(f"Done. Successfully created {success_count} of {total} combined raster(s).")
        self.start_btn.setEnabled(True)
        self.cancel_btn.setEnabled(False)
        self.worker = None

if __name__ == "__main__":
    app = QApplication.instance()
    standalone = app is None
    if standalone:
        app = QApplication(sys.argv)

    window = RasterCombinerWindow()
    window.show()

    if standalone:
        exec_fn = getattr(app, "exec", getattr(app, "exec_", None))
        sys.exit(exec_fn())
