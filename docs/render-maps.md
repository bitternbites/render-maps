# `render-maps`：純 Rust 低飽和度生態地圖 CLI 設計文件

*   **Author:** Bittern Bites
*   **Status:** Approved
*   **Date:** 2026-12-07

--------------------------------------------------------------------------------

## Overview

`render-maps` 是一個獨立的純 Rust CLI 工具（位於 `/opt/repo/bitternbites/render-maps`），將單一 Google Maps GPS 連結（`https://www.google.com/maps?q=loc:<lat>,<lon>`）一次轉換為風格固定、可重現的低飽和度色調正方形地圖（`.svg` 與 `.png`），專供列印在 **7cm × 7cm 相片紙**上貼入個人手帳。

本工具以 OpenFreeMap 的預建向量圖磚（MVT）取代舊版 Python skill（`render-map-2nd`）的 Overpass API、`scipy` 影像處理與外部 `rsvg-convert` 工具鏈，在零執行期 AI 介入下輸出固定樣式並涵蓋大台北內陸與海岸區域。所有圖磚與固定繁體中文字型皆遵循 XDG Base Directory 快取規範，並由純 Rust 柵格化引擎提供獨立 `SVG -> PNG` 重繪閉環。每次產圖預設輸出 `.svg` 與三張正方形 PNG（低飽和度渲染圖、原始 OSM 底圖、50/50 疊合圖）供人工核對地理對齊度。

## The Problem

目前透過既有 AI skill（`render-map-2nd`）產出個人手帳地圖存在四個具體痛點：

1.  **輸出風格漂移**：每次透過 AI 執行 skill 時，AI 容易依當次對話微調參數、顏色或手動補字，導致不同日期的手帳地圖外觀不一致，無法形成固定系列感。
2.  **工具鏈脆弱且欠缺海岸線支援**：現有流程依賴 Python 科學計算套件（`numpy` / `scipy` / `PIL`）、外部 `rsvg-convert` 與公開 Overpass API。Overpass 冷啟動延遲高且偶發逾時截斷；同時舊版未處理 OSM `natural=coastline` 海洋多邊形，在八里／淡水／台灣海峽等海岸地點無法正確區分陸地與海洋。
3.  **7cm × 7cm 實體列印可讀性落差**：`render-map-2nd` 預設輸出 `1200×1200 px` 卻標記 300 DPI（實體會放大為 10.16cm），且標籤字級僅 20–24 px；縮印至 7cm × 7cm 相片紙時繁中文字僅剩 1.17–1.40 mm（約 3.3–4 pt），實際無法閱讀。
4.  **後編輯補點缺乏座標契約與純 Rust 重繪閉環**：手帳地圖偶爾需要由人工或 agent 額外加上標記點或補上被自動過濾掉的冷門景點，但舊版 `.svg` 未記錄地圖投影參數，後續編輯者無法將 `(lat, lon)` 精準換算為畫布像素座標，且編輯完 `.svg` 後若禁用 `rsvg-convert`，缺少一致的純 Rust 轉檔入口。

## Goals

*   **單一純 Rust 執行檔與位元組確定性**：不依賴 Python、`scipy` 或外部 `rsvg-convert`，執行期零 AI 介入；相同輸入與快取狀態下，多次執行產出位元組完全一致的 `.svg` 與 `.png`。
*   **單步單連結輸入（v1）**：正確解析 `https://www.google.com/maps?q=loc:<lat>,<lon>`（含基本 URL 編碼、無害 query 參數正規化與有效經緯度值域驗證），對延後支援格式回傳明確錯誤與指引。
*   **涵蓋大台北內陸與海岸線的完整底圖**：呈現主要道路、簡化捷運路線、自然區塊與水域（森林、草地、公園、濕地、沙灘、河川／湖泊、海岸線與海洋）以及著名景點，在八里／淡水等河口與海岸地點正確區分陸地與海洋。
*   **鎖定 7cm × 7cm 實體印刷與範例文字規格**：輸出 `1200×1200 px` 正方形並寫入對應 7cm × 7cm 的 PNG `pHYs` 解析度（435 DPI），依 `Technical Plan §5` 鎖定字級、光暈與符號比例以確保實體相紙可讀性。
*   **誤差受限的純向量平滑**：將鋸齒邊緣平滑為柔和曲線，同時將相對於原始 MVT 頂點的總偏移約束於 `2.5 px` 上限內。
*   **確定性繁體中文字型供給**：首次執行自固定來源下載繁體中文字型並驗證 SHA-256 存入 XDG 快取；排版量測與 PNG 柵格化共用該字型，缺失或校驗失敗即硬報錯、禁止靜默回退系統字型。
*   **可後編輯 SVG 契約與獨立純 Rust 重繪閉環**：`.svg` 檔頭嵌入版本化投影 `<metadata>`、檔尾保留 `<g id="landmarks">` 與 `<g id="markers">` 群組，並透過 `rasterize` 子命令支援補點後產出一致的列印 PNG（及選用離線疊合驗證圖）。
*   **預設三張正方形人工驗證圖**：`render` 預設輸出 `.svg` 與三張正方形 PNG（低飽和度渲染圖、同視口原始 OSM 底圖、50/50 疊合驗證圖），同時提供 `--no-verify` 避免外部 OSM 光柵圖磚限流卡死核心產圖。
*   **XDG Base Directory 版本化快取**：所有 MVT 圖磚、OSM 光柵圖磚與字型皆存入 `$XDG_CACHE_HOME/render-maps/v1/`（未設時回退 `~/.cache/render-maps/v1/`），採單檔原子寫入避免中斷損毀快取。

## Non-Goals

*   **v1 延後的輸入與輸出格式**：不支援 Google Maps 短網址（`maps.app.goo.gl`）、長網址 `@lat,lon` / `!3d!4d`、本機照片 EXIF GPS、GPX 軌跡檔讀取或輸出。
*   **Overpass API 與自建海岸線／Multipolygon 管線**：不向 Overpass 查詢原始 OSM XML/JSON，也不自行實作 `natural=coastline` 邊界封閉或本地北台灣 `land-polygons` 資料打包。
*   **執行期外部主題引擎與 AI 微調**：不載入外部客製化 `muted.theme.json` 或數十項樣式覆寫參數，避免重現逐次微調造成的風格漂移。
*   **互動式 GUI、Web 服務或內建 SVG 修改器**：不實作預覽視窗、HTTP 伺服器或透過 CLI 修改既有 `.svg` 節點的命令（補點由使用者或 agent 依 `<metadata>` 契約直接編輯 `.svg` 檔案，再呼叫純 Rust 重繪入口）。
*   **向下相容舊版 `render-map-2nd` 產物**：不讀取或遷移 `/tmp/osm_*` 快取，也不保證解析未含投影 `<metadata>` 的舊版 `.svg`。

## Open Questions

無（實作前需對八里 OpenFreeMap `z14` 圖層覆蓋與 `FONT_SHA256` 執行一次前置實測鎖定，詳見 `## Risks & Mitigations`）。

## Critical User Journeys (CUJs)

### CUJ 1: 單步產出 7cm × 7cm 手帳地圖與人工對齊驗證圖

*   **Given**: 本機已安裝 `render-maps` 執行檔且具備網路連線；`$XDG_CACHE_HOME/render-maps/v1/` 尚未快取目標地點圖磚或字型。
*   **When**: 使用者執行 CLI 並傳入單一 Google Maps GPS 連結（例如 `'https://www.google.com/maps?q=loc:25.1676167,121.4200611'`）與輸出路徑。
*   **Then**:
    1.  工具首次自動下載鎖定版本的繁體中文字型，驗證 SHA-256 後原子寫入 XDG 字型快取。
    2.  工具抓取對應視口的 MVT 向量圖磚與原始 OSM 光柵圖磚並寫入 XDG 版本化快取。
    3.  於指定輸出目錄產出 4 個檔案：低飽和度 `.svg`、低飽和度 `.png`（`1200×1200 px`，PNG `pHYs` 標記 `435 DPI`）、同視口原始 OSM 底圖 `.png`、以及 50/50 疊合驗證 `.png`。
    4.  使用者檢視 3 張正方形 PNG，確認海岸線／河川／主要道路與原始 OSM 對齊、陸海區分正確、文字採 `42/40 px` 規格且無重疊裁切。

### CUJ 2: 溫快取重複執行與確定性重現

*   **Given**: 目標地點所需的 MVT 圖磚、OSM 圖磚與繁體中文字型已存在於 `$XDG_CACHE_HOME/render-maps/v1/`。
*   **When**: 使用者以相同連結與參數再次執行 CLI（且未指定 `--refresh`）。
*   **Then**:
    1.  工具直接命中本地 XDG 快取，不重抓圖磚與字型。
    2.  產出的 `.svg` 與 3 張 `.png` 與前次執行在位元組層級完全一致。

### CUJ 3: Agent 補上遺漏景點或額外標記並以純 Rust 重繪 PNG

*   **Given**: 既有產出的 `<stem>.svg`（以及同目錄的 `<stem>.png` 與 `<stem>-osm.png`）缺少某個被上游 MVT 過濾掉的冷門生態景點，或使用者想在同一張手帳地圖追加第二個標記點。
*   **When**: 下游 agent 讀取 `<stem>.svg` 檔頭的 `<metadata>` 投影參數，依標準 EPSG:3857 公式將新座標 `(lat, lon)` 換算為畫布像素 `(x, y)`，把標記／地標節點寫入檔案尾端的 `<g id="markers">` 或 `<g id="landmarks">`，再執行 `render-maps rasterize <stem>.svg --force --osm <stem>-osm.png --overlay <stem>-overlay.png`（或改指定新 `--out` 路徑免覆寫原檔）。
*   **Then**:
    1.  重繪入口載入同一份 XDG 鎖定繁體中文字型並以 `resvg` 柵格化更新後的 `.svg`，單檔原子寫入更新後的 `<stem>.png`。
    2.  若提供 `--osm` 與 `--overlay`，零網路重算 50/50 疊合驗證圖，讓使用者可直接目視確認新標記與真實地理座標精準對應；產出的 PNG 保留一致字型、色票、`1200×1200 px` 與 `435 DPI` `pHYs`。

### CUJ 4: 不支援輸入格式或外部依賴異常時的安全失敗

*   **Given**: 使用者誤貼 v1 尚未支援的 `maps.app.goo.gl` 短網址，或首次下載字型時發生網路中斷／SHA-256 校驗不符，或既有輸出目錄已有已被修改過的 `.svg`。
*   **When**: 使用者執行 CLI。
*   **Then**:
    1.  工具以 `exit code 1` 終止，並透過 `tracing::error!` 在 `stderr` 指出具體原因與下一步操作（例如提示改用 `?q=loc:lat,lon`、加上 `--no-verify` 跳過受限的 OSM 驗證底圖、或加上 `--force` 覆寫）。
    2.  不寫入損壞的快取檔、不靜默回退系統字型、不覆寫既有輸出檔，並於失敗時自動清理未提交的暫存檔（若於最終多檔依序提交期間遇 I/O 異常，則以 `tracing::error!` 明確列出已提交與未提交路徑）。

## Technical Plan (Architecture)

### 1. 系統架構與資料流

系統由單一純 Rust CLI 執行檔 `render-maps` 組成，對外暴露兩個子命令（`render` 與 `rasterize`），內部將「核心渲染管線（MVT → SVG → PNG）」與「人工驗證管線（OSM 光柵底圖 → 50/50 疊合）」解耦為獨立模組，兩者共用同一套 Web Mercator 投影數學、XDG 版本化原子快取與純 Rust 字型柵格化引擎。

```mermaid
flowchart TD
    CLI_R["CLI: render"] --> PARSE["Input Parser & Validator\n?q=loc:lat,lon + --name check"]
    PARSE --> PROJ["Web Mercator Projection\nEPSG:3857 · 1200x1200 px"]

    PROJ --> P1_FONT["Phase 1A: ensure_font\nSans2.004 raw OTF + SHA-256"]
    PROJ --> P1_MVT["Phase 1B: OpenFreeMap MVT\nz_mvt = min(z, 14) · 9-16 tiles"]
    PROJ -. "unless --no-verify" .-> P1_OSM["Phase 1C: OSM Raster Tiles\nz_osm = z · Semaphore(2)"]

    P1_FONT --> CACHE[("XDG v1 Atomic Cache\nmvt / osm-tiles / fonts")]
    P1_MVT --> CACHE
    P1_OSM --> CACHE

    P1_MVT --> MVT_GEO["MVT Decode + Classifier (BTreeMap)\nInt-Grid i_overlay + Bounded Smooth"]
    P1_OSM --> OSM_CROP["Subpixel Bilinear Crop\n1200x1200 OSM Basemap"]

    P1_FONT --> P2_LAYOUT["Phase 2 (spawn_blocking): rustybuzz Layout\n+8px halo collision & [-16,1216] clip"]
    MVT_GEO --> P2_LAYOUT

    P2_LAYOUT --> SVG_EMIT["SVG Emitter\nschema v1 metadata + 0.1px rounding"]
    SVG_EMIT --> COMMIT_R["Single-File Atomic Commit\nstem.svg, stem.png,\nstem-osm.png, stem-overlay.png"]
    SVG_EMIT --> RESVG["Pure-Rust Rasterizer\nusvg (isolated) + resvg + png pHYs 435 DPI"]

    RESVG --> COMMIT_R
    RESVG -. "unless --no-verify" .-> BLEND["50/50 Overlay Blender"]
    OSM_CROP --> COMMIT_R
    OSM_CROP --> BLEND
    BLEND --> COMMIT_R

    CLI_Z["CLI: rasterize input.svg"] --> Z_FONT["ensure_font (XDG v1)"]
    Z_FONT --> Z_RESVG["Pure-Rust Rasterizer\nusvg (isolated) + resvg + png pHYs 435 DPI"]
    CLI_Z --> Z_RESVG
    Z_RESVG --> COMMIT_Z["Single-File Atomic Commit\nout.png"]
    Z_RESVG -. "optional --osm + --overlay" .-> Z_BLEND["Local 50/50 Overlay Blender"]
    Z_BLEND --> COMMIT_Z
```

### 2. CLI 介面與輸出保護契約

*   **主繪圖命令**：
    ```text
    render-maps render <URL> --out-dir <DIR> [--name <STEM>] [--zoom <Z>] [--no-verify] [--refresh] [--force] [-v | -q]
    ```
    *   `<URL>`：必填，接受 `https://www.google.com/maps?q=loc:<lat>,<lon>`（容許 `http://`、`www.` 省略、URL 編碼 `%2C`/`%3A` 與無害查詢參數如 `hl=zh-TW`）。座標必須為有限浮點數且滿足 `lat ∈ [-85.05112878, 85.05112878]`、`lon ∈ [-180.0, 180.0]`。若偵測到延後格式（`maps.app.goo.gl`、`/@lat,lon`、`!3d!4d`、`.gpx`、圖片副檔名），透過 `tracing::error!` 輸出明確原因與指引至 `stderr`（提示改用 `?q=loc:<lat>,<lon>` 或回退舊版 `render-map-2nd`）並以 `exit code 1` 終止。
    *   `--out-dir <DIR>`：必填，不存在時自動建立。
    *   `--name <STEM>`：選填；省略時依座標與縮放產出確定性檔名 `map-<lat6>-<lon6>-z<zoom>`（例如 `map-25.167617-121.420061-z15`）。傳入值嚴格驗證為單一合法檔名元件，拒絕包含 `/`、`\`、`..`、開頭 `.`、空字串或控制字元，防止路徑遍歷寫出 `--out-dir` 之外。
    *   `--zoom <Z>`：選填整數，預設 `15`，允許範圍 **`14..=16`**（使 `z14` MVT 最大過採樣倍數不超過 `4×`，維持固定 7cm 線寬、字級與圖磚數量可控）。
    *   `--no-verify`：選填旗標，預設關閉。開啟時略過 Phase 1C 的 OSM 光柵底圖抓取與 50/50 疊合，僅輸出 `<stem>.svg` 與 `<stem>.png`，避免 `tile.openstreetmap.org` 限流阻斷核心地圖產出。
    *   `--refresh`：忽略既有快取（圖磚與 TileJSON），重新抓取並原子覆寫快取（字型檔仍依 SHA-256 驗證，不重複下載已通過校驗的字型）。
    *   `--force`：允許覆寫既有輸出檔。未帶 `--force` 時，除於啟動前置檢查任一目標檔是否已存在外，最終提交改採不覆寫既有目標之單檔原子原語（`hard_link` + `unlink`），徹底消除 TOCTOU 競態以保護已被人工或 agent 編修的 `.svg`。
    *   輸出檔案：預設產出 4 個檔案（`<stem>.svg`、`<stem>.png`、`<stem>-osm.png`、`<stem>-overlay.png`；帶 `--no-verify` 時為前 2 檔）。全部產物先寫入同目錄暫存檔（附 RAII drop guard），待全部生成完畢後依序單檔原子提交；單檔層級具原子性，跨檔屬最佳努力提交，若中途發生 I/O 失敗會自動刪除未提交暫存檔並以 `tracing::error!` 明確回報已提交路徑。
*   **獨立後編輯重繪命令**：
    ```text
    render-maps rasterize <INPUT_SVG> [--out <OUTPUT_PNG>] [--osm <OSM_PNG> --overlay <OVERLAY_PNG>] [--force] [-v | -q]
    ```
    *   讀取經使用者或 agent 編修後的 `.svg`（檔案大小上限 `10 MB`），呼叫 `ensure_font` 取得 XDG 鎖定繁體中文字型（冷快取缺失時自動下載並驗 SHA-256），透過純 Rust `resvg` 單檔原子輸出 `1200×1200 px`、`435 DPI` `pHYs` 之 `.png`（未指定 `--out` 時預設為同目錄同名 `.png`）。
    *   覆寫保護與 `render` 一致：未帶 `--force` 且目標 `--out`（或 `--overlay`）已存在時，拒絕覆寫並以 `exit code 1` 終止（以不覆寫原語提交）。
    *   當同時傳入 `--osm <OSM_PNG>` 與 `--overlay <OVERLAY_PNG>` 時，零網路讀取本地既有 `1200×1200` OSM 底圖並重算 50/50 疊合驗證圖（同樣採單檔原子寫入），補齊 CUJ 3 補點後的座標核對閉環。

### 3. 投影與座標系統（Web Mercator / EPSG:3857）

*   統一採用標準 Web Mercator（`EPSG:3857`），`TILE_SIZE = 256.0`，世界像素寬度 `W(z) = 256.0 * 2^z`。
*   `(lat, lon) -> (x, y)` 標準換算公式（亦為下游 agent 依 SVG `<metadata>` 補點之唯一規範公式）：
    ```text
    W(z) = 256.0 * 2^z
    wx = (lon + 180.0) / 360.0 * W(z)
    lat_rad = lat * pi / 180.0
    wy = (1.0 - asinh(tan(lat_rad)) / pi) / 2.0 * W(z)
    origin_world_x = center_wx - 600.0
    origin_world_y = center_wy - 600.0
    x = wx - origin_world_x
    y = wy - origin_world_y
    ```
*   畫布鎖定 `1200 × 1200 px`（對應實體 `70 mm × 70 mm` 相片紙，解析度 `1200 / 0.07 ≈ 17142.86 px/m`，PNG `pHYs` 寫入 `17143 px/m`、`unit=Meter`，等效 `435.43 DPI`），目標定位點固定落於 `(600.0, 600.0)`。
*   **MVT 縮放層對應**：OpenFreeMap OpenMapTiles 最高原生圖磚層為 `z14`。抓取層級統一為 `z_mvt = min(zoom, 14)`，覆蓋視口外擴 `128 px` 緩衝區（`1456 × 1456 px`）之圖磚網格（於 `z15` 下單張 `z14` 圖磚寬 `512 px`，覆蓋 3×3 至 4×4 即 **`9–16` 張 `z14` 圖磚**；`tx` 依 `mod 2^z_mvt` 環繞處理換日線）。向量座標縮放不引入光柵放大鋸齒，幾何解析度受限於 `z14` 原生圖磚之 4096 整數網格與上游預簡化精度。
*   **OSM 光柵底圖對齊**：向 `tile.openstreetmap.org/{z}/{x}/{y}.png` 抓取 `z_osm = zoom` 的 256×256 圖磚，圖磚索引範圍為 `[floor(origin / 256.0) ..= floor((origin + 1200.0) / 256.0)]`（涵蓋雙線性內插邊界所需 `+1 px` 取樣核支援，`tx` 依 `mod 2^z_osm` 處理），拼接後依精確亞像素偏移 `(dx, dy) = (origin_world_x - tx_min * 256.0, origin_world_y - ty_min * 256.0)` 雙線性裁切出 `1200×1200` 影像。

### 4. XDG 版本化原子快取、網路政策與字型供給

*   **快取根目錄**：若環境變數 `XDG_CACHE_HOME` 存在且非空，使用 `$XDG_CACHE_HOME/render-maps/v1`；否則回退 `$HOME/.cache/render-maps/v1`。
*   **分層目錄結構**：
    ```text
    $XDG_CACHE_HOME/render-maps/v1/
    ├── mvt/openfreemap/
    │   ├── tilejson.json              # 快取之 OpenFreeMap TileJSON 與解析版本
    │   └── <version>/<z>/<x>/<y>.pbf  # 原始 MVT 圖磚
    ├── osm-tiles/<z>/<x>/<y>.png      # 原始 OSM 光柵圖磚
    └── fonts/
        └── NotoSansCJKtc-Regular.otf  # 鎖定版本繁體中文字型
    ```
*   **OpenFreeMap 端點與 TileJSON 自癒刷新**：
    *   固定 TileJSON 端點鎖定為 `https://tiles.openfreemap.org/planet`；`<version>` 由回應 JSON 之 `tiles[0]` URL 路徑版本段擷取（若無明確版本段則取 `tiles[0]` 之 SHA-256 前 12 碼）。
    *   平常（無 `--refresh`）優先使用已快取之 `tilejson.json`，維持溫快取零網路確定性（CUJ 2）。
    *   若抓取任何未快取 `.pbf` 時收到 **HTTP 404 或 410**（代表上游輪替淘汰了舊週快照），自動記錄 `tracing::warn!`、重新抓取一次最新 `tilejson.json` 取得新 `<version>`、改以新 `<version>` 重新抓取本次 `render` 所需的**全部** MVT 圖磚（確保單次渲染不混用跨版本圖磚）；舊 `<version>/` 目錄僅於顯式指定 `--refresh` 時自動回收，避免破壞其他已快取地點的離線 CUJ 2 命中。
*   **原子寫入、RAII 清理與並行安全**：所有快取與輸出暫存檔寫入同目錄唯一路徑 `<path>.tmp.<pid>.<atomic_seq>` 並以 RAII drop guard 包覆，確保 `tokio::try_join!` 取消或發生錯誤時自動刪除殘留 `.tmp.*` 檔；圖磚快取完成寫入後直接以 POSIX `rename` 原子置換（免去對可重抓快取逐檔 `fsync`），一次性字型快取與最終使用者輸出則在提交前執行 `sync_all()`。讀取時若偵測損壞（無效 protobuf、無效 PNG 或字型 SHA-256 不符），記錄 `tracing::warn!`、移除壞檔並觸發重抓。
*   **非同步 HTTP（`tokio` + `reqwest`）與分主機併發上限**：使用 `tokio` multi-thread runtime 與 `reqwest`（`rustls-tls`, `gzip`），設定明確逾時常數（connect `10s`、read `30s`、單一請求 total `60s`）。所有請求附帶符合 OpenStreetMap Foundation（OSMF，Tile Usage Policy：`https://operations.osmfoundation.org/policies/tiles/`）之 `User-Agent: render-maps/<version> (+https://github.com/bitternbites/render-maps)`；以 `tokio::sync::Semaphore` 限制分主機連線數（`tile.openstreetmap.org` 上限 **2**、OpenFreeMap 上限 **4**），遇 HTTP 429/5xx 依 `Retry-After` 與指數退避最多重試 3 次。
*   **固定繁中字型供給**：鎖定單一 `.otf` 檔（免 `.zip` 解壓）——`https://github.com/notofonts/noto-cjk/raw/Sans2.004/Sans/OTF/TraditionalChinese/NotoSansCJKtc-Regular.otf`（`NotoSansCJKtc-Regular.otf`）與其完整 SHA-256 digest。首次執行下載並通過 SHA-256 驗證後原子存入 `v1/fonts/`；後續載入先檢查檔案完整性，任一環節失敗即以 `tracing::error!` 輸出詳細原因（URL、期望與實際 SHA-256、快取路徑）至 `stderr` 並以 `exit code 1` 硬終止，**絕不**呼叫 `fontdb::Database::load_system_fonts()` 回退系統字型。

### 5. OpenMapTiles 分類、跨圖磚拼接與誤差受限平滑

*   **表驅動分類器（`MvtClassifier`）**：將 OpenFreeMap OpenMapTiles 圖層集中對應至固定低飽和度繪圖層（由底至頂），所有集合統一使用 `BTreeMap` / `BTreeSet` 並依確定性鍵排序：
    1.  `background`：陸地底色 `#E8E4DC`（`1200×1200` 矩形）。
    2.  `natural-zones`（位於水體下方，避免自然綠地溢過海岸線或河岸）：
        *   `landcover`：`wood` → 森林 `#B8C7B2`、`grass` → 草地 `#D7DEC7`、`wetland` → 濕地 `#CFD5BD`、`sand` → 沙灘 `#E0D5BC`。
        *   `park` 圖層（`national_park`、`nature_reserve`）與 `landuse` 圖層（`park`、`cemetery`、`garden`）→ 公園／保護區 `#C7D8C5`。
    3.  `water`（OpenMapTiles `water` 圖層提供預封閉之海洋與內陸水體多邊形，搭配下方跨磚聯集處理海岸與河口拓撲）：
        *   `water-areas`：`water` 多邊形填色 `#B4C8D0`。
        *   `waterways`：`waterway` 折線（`river` `10 px`、`canal` `8 px`、`stream` `4 px`，皆 `#B4C8D0`）。
    4.  `roads`：`transportation`（`motorway` `10 px` `#F8F6F1`、`trunk`/`primary` `8 px` `#F5F3EE`、`secondary` `5 px` `#EFECE5`，`stroke-linecap="round"`、`stroke-linejoin="round"`）。
    5.  `transit`：`transportation`（`class=transit`、`subclass=subway|light_rail`，排除 `service` 軌道；台北高架／地下段於實作前以實測 `z14` 圖磚確認實際分類），以單一固定低飽和度軌道色 `#5B8A72`、線寬 `6 px` 繪於道路之上，不輸出站名文字。
    6.  `labels`：`water_name` 與 `place` 中之重要海域／河川／自然地理名稱，解碼階段僅保留位於圖磚內界 `[0, extent)` 之點地物並依正規化名稱去重（保留距視口中心最近者）；語系優先序 `name:zh-Hant` → `name:zh` → `name:zh-Hans` → `name`；字級 **`42 px`**、填色 `#666560`、白色光暈描邊 **`8 px`**（`#F5F3EE`）。
    7.  `landmarks`：`poi`、`mountain_peak` 與具名稱之 `park`（篩選自然保護區、公園、博物館、風景區、觀景台、古蹟、沙灘、山峰；多邊形地標以視口裁切後之內部代表點 `geo::InteriorPoint` 作為點錨點，並依正規化名稱去重），依 `(類別權重, 上游 rank, 距中心距離, 名稱)` 確定性排序；字級 **`40 px`**、光暈 **`8 px`**，搭配圓形地標徽章（`r=26 px`、`fill="#F5F3EE"`、`stroke="#666560"`、`stroke-width="2.5"`、內點 `r=9 px`）。
    8.  `markers`（最上層、位於 SVG 檔尾）：目標定位點（外暈 `r=34 px` `#B85A4D` `fill-opacity="0.22"`、白環 `r=16 px` `#F5F3EE`、實心點 `r=10 px` `#B85A4D`）。
*   **跨圖磚接縫消除、視口裁切與誤差受限曲線平滑**：
    *   **整數格座標跨磚多邊形聯集（`water-areas`、`natural-zones`）**：在統一的精確整數全域圖磚座標系 `(tile_x * extent + local_x, tile_y * extent + local_y)` 中裁除各圖磚 buffer 並執行 `i_overlay` 2D 布林聯集（從結構上避免浮點 1-ULP 微縫），完成合併後再投影為 `f64` 視口像素座標、過濾碎塊（自然區塊 `< 220 px²`、水體 `< 80 px²`），接著執行 RDP 簡化（水體 `ε = 1.0 px`、自然區塊 `ε = 1.5 px`）與閉合向心 Catmull-Rom（`α = 0.5`）平滑。
    *   **共享邊界 degree-2 跨磚折線拼接（`waterways`、`roads`、`transit`）**：裁至精確圖磚內界後，**僅允許**拼接同時滿足下列條件的跨磚端點：（a）兩端點皆落於共享圖磚邊界上、（b）於該圖層圖形中為拓撲 degree-2（排除 T 字／十字路口與匯流點）、（c）同 `(layer, class, subclass, brunnel)`（不依賴 `transportation` 不存在的 `name` 屬性）、（d）端點距離 `≤ 1.5 px` 且切線夾角連續（`≤ 45°`）。拼接後依 `ε = 1.0 px` 執行 RDP 與向心 Catmull-Rom（`α = 0.5`）。
    *   **端對端總偏移上限與確定性回退**：直接針對**未簡化之原始拼接／聯集 MVT 頂點**，以多採樣點（每段貝茲曲線檢查 `t ∈ {0.25, 0.5, 0.75}`）量測總偏移量；若任一段超過 **`2.5 px`**（7cm 紙面約 `0.15 mm`、z15 約 `10 m`），採唯一確定性張力折半回退序（`0.5 -> 0.25 -> 0.125 -> 直線段`）；閉合多邊形平滑後若檢出環自交，該環直接回退為 RDP 直線段。`-v` 日誌與單元測試均回報相對於原始頂點之 max / p95 偏移量。
    *   **輸出前視口裁切**：所有平滑後之多邊形與折線於序列化進 `.svg` 前皆裁切至 `[-16.0, 1216.0]`（`1200×1200` 加最大線寬餘裕），確保不寫入大片視口外廢棄幾何。

### 6. 確定性排版、SVG `<metadata>` 契約與純 Rust 柵格化

*   **`rustybuzz` 真實塑形量測與 2D 碰撞排版**：重用 `usvg` 依賴樹中的 `rustybuzz` 讀取 XDG 鎖定字型檔，實算每段繁中／英文標籤於 `42 px`／`40 px` 下的實際塑形字寬與字高，並將碰撞盒每側外擴 `4 px`（計入 `8 px` 白色光暈描邊）。預先保留目標定位點區域與畫布四邊 `24 px` 安全邊界；先排 `#labels`（上限 6 個），再排 `#landmarks`（含 `r=26` 徽章與文字，上限 6 個），逐一嘗試固定候選偏移方位（下方、上方、右側、左側），於 `-v` 記錄每個捨棄標籤的原因（`collision` / `out_of_bounds` / `budget_exceeded`）。
*   **Agent 友善 SVG 結構與公開契約**：
    *   所有座標固定四捨五入至小數點後 1 位（`0.1 px ≈ 0.006 mm`），控制單檔體積於 ~30–120 KB。
    *   檔案前 ~15 行嵌入版本化投影 `<metadata>`（以下範例數值已依 §3 EPSG:3857 公式精確驗算），檔案尾端放置 `<g id="landmarks">` 與 `<g id="markers">` 並鎖定單層可編輯 `<text paint-order="stroke" dominant-baseline="central">`：
        ```xml
        <svg xmlns="http://www.w3.org/2000/svg" width="1200" height="1200" viewBox="0 0 1200 1200">
          <metadata id="render-maps-meta">
            <render-maps:projection xmlns:render-maps="https://bitternbites.dev/ns/render-maps/v1"
              schema_version="1"
              projection="EPSG:3857"
              tile_size="256"
              center_lat="25.1676167"
              center_lon="121.4200611"
              zoom="15"
              width="1200"
              height="1200"
              dpi="435"
              physical_mm="70"
              origin_world_x="7022996.5"
              origin_world_y="3587433.1"
              primary_marker_x="600.0"
              primary_marker_y="600.0" />
          </metadata>
          ...
          <g id="landmarks" font-family="Noto Sans CJK TC" font-size="40" text-anchor="middle" dominant-baseline="central">
            <!-- Agent 補景點範本：徽章 + 單層描邊光暈文字 -->
            <circle cx="551.7" cy="443.6" r="26" fill="#F5F3EE" stroke="#666560" stroke-width="2.5"/>
            <circle cx="551.7" cy="443.6" r="9" fill="#666560"/>
            <text x="551.7" y="399.6" fill="#666560" stroke="#F5F3EE" stroke-width="8" paint-order="stroke" stroke-linejoin="round">挖子尾自然保留區</text>
          </g>
          <g id="markers">
            <!-- Agent 補標記範本：目標定位點三層同心圓 -->
            <circle cx="600.0" cy="600.0" r="34" fill="#B85A4D" fill-opacity="0.22"/>
            <circle cx="600.0" cy="600.0" r="16" fill="#F5F3EE"/>
            <circle cx="600.0" cy="600.0" r="10" fill="#B85A4D"/>
          </g>
        </svg>
        ```
*   **純 Rust PNG 柵格化、泛型字族綁定與外部資源隔離**：
    *   建立空的 `usvg::fontdb::Database`（禁止呼叫 `load_system_fonts()`），僅載入 XDG 鎖定字型，並顯式綁定 `usvg::Options::font_family = "Noto Sans CJK TC"` 以及 `fontdb` 三大泛型字族（`set_sans_serif_family`、`set_serif_family`、`set_monospace_family` 皆指向 `"Noto Sans CJK TC"`），避免 agent 新增 `<text>` 未寫全 `font-family` 時靜默掉字。
    *   安全隔離：`usvg::Options::resources_dir = None`，且顯式覆寫 `usvg::Options::image_href_resolver.resolve_string = Box::new(|_, _| None)` 與 `resolve_data = Box::new(|_, _, _| None)`，徹底阻擋 `usvg` 預設解析器讀取本機絕對路徑、`file://`、HTTP 或內嵌外部影像；輸入 SVG 超過 `10 MB` 直接拒絕。
    *   經 `resvg::render` 繪至 `tiny_skia::Pixmap(1200, 1200)` 後，由 `png` crate 以 24-bit RGB（不透明地圖影像）與 `png::Compression::Fast` 編碼，顯式寫入 `pHYs`（`17143 px/m`, `Meter`）。同一模組同時服務 `render` 與 `rasterize`。

### 7. 兩階段平行運算模型（`tokio` 協調 I/O 與 CPU，不做 `rayon` 資料平行）

採用單一 `tokio` runtime 專責協調網路 I/O 併發與阻斷式 CPU 任務（`tokio::task::spawn_blocking`），刻意不引入 `rayon` 細粒度資料平行，並拆分為明確的兩階段以消除跨分支資料依賴死結：

*   **Phase 1（三路完全獨立併發，`tokio::try_join!`）**：同時啟動三條無互相依賴的任務（加 `--no-verify` 時省略第 3 條）：
    1.  **字型分支（`ensure_font`）**：async 檢查或首次下載 XDG 繁中字型，並於 `spawn_blocking` 驗證 SHA-256，回傳 `Arc<Vec<u8>>`。
    2.  **MVT 幾何分支（`fetch_and_build_mvt_geometry`）**：以 `Semaphore(4)` 非同步抓取 `z_mvt = min(zoom, 14)` 之 MVT 圖磚 → 轉入 `spawn_blocking` 依 `BTreeMap` 固定鍵序單執行緒完成解碼、分類、整數格 `i_overlay` 聯集與受限平滑，回傳準備好待排版的幾何與候選標籤集合。
    3.  **驗證底圖分支（`fetch_and_crop_osm_basemap`）**：以 `Semaphore(2)` 嚴守 OSMF 政策非同步抓取 `z_osm = zoom` OSM 光柵圖磚 → 轉入 `spawn_blocking` 完成拼接與亞像素裁切，回傳 `1200×1200` OSM 底圖影像。
*   **Phase 2（匯合後單執行緒確定性執行，`spawn_blocking`）**：待 Phase 1 三路匯合取得字型、幾何與（選用）OSM 底圖後，於單一 `spawn_blocking` 任務依序執行 `rustybuzz` 碰撞排版 → 視口裁切與 SVG 輸出 → `resvg` PNG 柵格化 → 50/50 疊合編碼，最後依序單檔原子提交輸出檔。
*   **取消與確定性邊界**：Phase 1 任一 async I/O 分支失敗時，`tokio::try_join!` 立即取消其餘未完成之網路請求（暫存檔由 RAII drop guard 自動清理）；已經開始執行的 `spawn_blocking` CPU 步驟屬非搶佔式，將於當前粗粒度步驟結束後自然退出（不寫入任何最終輸出檔）。因所有 CPU 計算皆以 `BTreeMap` 固定鍵序單執行緒完成，保證相同快取下位元組完全一致。

### 8. 可觀測性與錯誤回報（`tracing` → `stderr`）

*   統一採標準 Unix `exit code 0`（成功）／`exit code 1`（失敗），不定義多組自訂數字 exit code；所有錯誤細節直接由 `tracing::error!` 寫入 `stderr`，每筆錯誤必帶結構化欄位（`stage`、`target`、`error` 與具體修復建議）。
*   透過 `tracing` / `tracing-subscriber` 輸出至 `stderr`（`stdout` 保持乾淨）：
    *   `-q`：僅輸出 `ERROR`。
    *   預設 `INFO`：輸出各階段進度與最終寫入的檔案路徑清單。
    *   `-v`：輸出 `DEBUG` 診斷資訊（Phase 1/2 耗時、快取命中率、MVT 原始與過濾後地物數、標籤捨棄原因、相對於原始 MVT 頂點之幾何平滑 max/p95 偏移量）。

## Alternatives Considered

### Alternative 1: 維持 AI Skill 執行期逐次微調參數

*   **Pros**: 零新程式碼開發成本，AI 可依每張地圖臨場客製化字體位置或補寫景點。
*   **Cons**: 不同日期與對話間容易出現色票、字級與排版漂移，無法建立一致的手帳系列視覺，且每次產圖皆消耗額外對話與推論成本。
*   **Reason for Rejection**: 無法滿足位元組確定性與零執行期 AI 介入的核心目標。

### Alternative 2: 保留 Python + `scipy` + 外部 `rsvg-convert` 包裝為固定 CLI

*   **Pros**: 可直接沿用既有 `render-map-2nd` 腳本，初期開發時間較短。
*   **Cons**: 高度依賴 Python 虛擬環境、`numpy`/`scipy`/`PIL` 套件版本與外部系統 `rsvg-convert`／Pango／Fontconfig，跨機確定性弱且不具備單一靜態執行檔的可攜性。
*   **Reason for Rejection**: 外部工具鏈相依過重，且不符合本專案建立單一純 Rust 執行檔的技術目標。

### Alternative 3: 以局部 BBox Overpass 查詢 `natural=coastline` 並自行封閉海洋多邊形

*   **Pros**: 不需額外靜態資料檔，全部圖層來自單一 Overpass 端點。
*   **Cons**: 全內陸或全外海視口會回傳 0 條海岸線導致無法判定陸海；淡水／八里河口多段進出 bbox 邊界時自行封閉演算法極易發生陸海反轉且靜默輸出錯圖。
*   **Reason for Rejection**: 實作複雜度高且在海岸河口區域存在嚴重的靜默陸海反轉風險。

### Alternative 4: 北台灣預裁切 OSM `land-polygons` ＋ Overpass API 查詢地物

*   **Pros**: 可讀取完整原始 OSM 標籤（`wetland`、`beach`、`nature_reserve`、`wikidata`），幾何未經第三方預簡化，且能以官方封閉陸地多邊形避免陸海反轉。
*   **Cons**: 受限於公開 Overpass API 的冷啟動延遲（數秒至十幾秒）、限流與 HTTP 200 內含 `"remark"` 靜默截斷問題；須自行實作 OSM multipolygon 內外環組裝與北台灣以外的越界處理。
*   **Reason for Rejection**: 相較預建 MVT 圖磚，Overpass 的不穩定性與 multipolygon 拓撲維護成本過高；v1 改以預建 MVT 換取冷啟動速度與預封閉海洋多邊形，並由 CUJ 3 的 SVG 後編輯閉環補足少數上游遺漏景點。

### Alternative 5: 靜態台灣 `.pmtiles` 歸檔（Protomaps v4）或 OpenMapTiles `--mvt-url` 抽象層

*   **Pros**: 靜態 `.pmtiles` 可永久凍結單一快照甚至離線執行；`--mvt-url` 抽象層則在 OpenFreeMap 故障時提供快速切換彈性。
*   **Cons**: Protomaps 官方託管需 API key，免 key 方案須自行長期裁切與託管台灣 `.pmtiles`；v1 加入額外來源覆寫與多端點快取命名空間會增加初期 CLI 介面與測試矩陣。
*   **Reason for Rejection**: 超出 v1 最小可行範圍；v1 鎖定免 key 的 OpenFreeMap 固定端點（OpenMapTiles schema），多來源擴充列於 `Future Improvements`。

### Alternative 6: v1 完全排除捷運路線圖層

*   **Pros**: 7cm × 7cm 畫布留白更單純，避免台北車站等交會區線條擁擠，也避開 OpenMapTiles 缺少北捷各線專屬顏色欄位的落差。
*   **Cons**: 在缺乏明顯河川或大型公園的台北都會區（如信義區等市區地段），少了捷運路線會顯著降低手帳讀者一眼對應空間方位的能力。
*   **Reason for Rejection**: 台北都會區手帳定位高度仰賴軌道空間參照；v1 採取折衷方案，保留單一固定低飽和度軌道色（`#5B8A72`）且不畫站名，兼顧方位辨識與 7cm 留白可讀性。

### Alternative 7: v1 同步支援短網址（`maps.app.goo.gl`）、`@lat,lon` / `!3d!4d`、EXIF 與 GPX

*   **Pros**: 涵蓋手機分享短網址、桌面瀏覽器長網址、相機照片與軌跡檔等所有日常輸入來源。
*   **Cons**: 需實作 HTTP redirect 追蹤、多種非穩定 URL 規則、EXIF 解析與 GPX XML 讀寫，拉長 v1 交付範圍並分散核心渲染與幾何對齊驗證焦點。
*   **Reason for Rejection**: 超出 v1 核心範圍；v1 先鎖定單一 `?q=loc:<lat>,<lon>` 格式，其餘格式留待 v2 擴充。

### Alternative 8: 依賴系統預設字型回退鏈，或將 ~16–20 MB 繁中字型內嵌進 binary／git repo

*   **Pros**: 系統字型回退零額外體積；內嵌字型則在首次執行時完全不需網路下載。
*   **Cons**: 系統回退鏈會造成跨機字寬與排版漂移，缺字時靜默輸出豆腐塊（`□□□`）；直接內嵌完整繁中字型會使執行檔與版本庫膨脹 ~16–20 MB。
*   **Reason for Rejection**: 兩者分別破壞跨機確定性或版本庫輕量性；改採首次執行下載固定 `.otf` 並驗證 SHA-256 後原子寫入 XDG 快取。

### Alternative 9: 將 `render-map-2nd` 的 5 階段柵格形態學閉運算管線完整移植至純 Rust

*   **Pros**: 最接近舊版 Python `scipy.ndimage` 產出的有機圓潤自然區塊外觀。
*   **Cons**: 須自建純 Rust 形態學閉運算、連通域標記、高斯模糊與 marching squares 等值線追蹤，維護成本高，且膨脹與模糊會造成 5–15 px 邊界漂移，與嚴格地理對齊衝突。
*   **Reason for Rejection**: 無法在純 Rust 維護成本與 `≤ 2.5 px` 地理對齊邊界間達標；改採整數格 `i_overlay` 聯集加上誤差受限向心 Catmull-Rom 平滑。

### Alternative 10: 改採 `827×827 px @ 300 DPI` 或沿用舊版 `20–24 px` 標籤字級

*   **Pros**: `827×827` 剛好對應 7cm × 7cm 的標準 300 DPI，像素量約為 `1200×1200` 的一半。
*   **Cons**: 與既有的 `1200×1200` 參考範例畫布比例不一致，且 20–24 px 字級縮印到 7cm 僅剩 1.2–1.4 mm（~3.3–4 pt）在實體相紙上難以閱讀。
*   **Reason for Rejection**: 不符合 7cm 實體印刷可讀性需求；鎖定與參考範例一致的 `1200×1200`（`42/40 px` 字級）並於 PNG `pHYs` 明確寫入對應的 `435 DPI`。

### Alternative 11: 導入 `rayon` 細粒度資料平行＋巢狀 `std::thread::scope`，或 SQLite/LRU 快取引擎

*   **Pros**: `rayon` 可在極大資料集下切分多核 CPU 運算；SQLite/LRU 適合高併發長駐服務與複雜快取淘汰政策。
*   **Cons**: 冷啟動瓶頸在 OSMF 網路 I/O（併發 ≤ 2），在單次執行的個人 CLI 上疊加 `rayon` 與巢狀執行緒池只增加依賴、執行緒爭用與跨執行緒確定性重排成本；SQLite 對扁平圖磚快取亦屬過度設計。
*   **Reason for Rejection**: 屬於過早最佳化（YAGNI）；CPU 運算於 `spawn_blocking` 內單執行緒依 `BTreeMap` 鍵序執行即可滿足延遲預算並消除確定性重排負擔。

### Alternative 12: 定義多組自訂數字 Exit Code（`2..6`）分類錯誤

*   **Pros**: 外部自動化腳本可單靠 `$?` 數值區分網路、字型、輸入或 I/O 錯誤。
*   **Cons**: 增加呼叫端對魔術數字的耦合與文件維護成本，對個人 CLI 與讀取 `stderr` 的 AI agent 實益有限。
*   **Reason for Rejection**: 維護收益低於複雜度；改採標準 `exit code 0 / 1`，並由 `tracing::error!` 輸出帶 `stage` 與修復建議的結構化錯誤至 `stderr`。

### Alternative 13: 同步 HTTP（`ureq`）搭配手動執行緒池取代 `tokio + reqwest`

*   **Pros**: 無 async runtime 依賴，編譯時間較短、執行檔體積較小（約少 1–2 MB），同步堆疊追蹤較直覺。
*   **Cons**: 需手寫跨分支協作取消（`AtomicBool`）與手動分主機併發計數器／工作佇列，且在長下載中斷時不如 async future 取消直覺。
*   **Reason for Rejection**: 為換取 `tokio::try_join!` 結構化網路取消、`tokio::sync::Semaphore` 宣告式分主機限流以及清晰的 Phase 1 / Phase 2 非同步與 `spawn_blocking` 邊界，選擇接受 `tokio + reqwest` 的編譯時間與體積代價。

## Non-Functional Requirements

*   **Performance & Latency**:
    *   **冷快取**（字型已就緒、一般寬頻網路、受 OSMF `Semaphore(2)` 約束）：目標 `≤ 8s` 完成全部 4 檔（帶 `--no-verify` 時目標 `≤ 3s`）。
    *   **溫快取**（全部圖磚與字型命中 XDG 本地快取）：採 `png::Compression::Fast` 與 24-bit RGB 輸出不透明影像，目標 `≤ 1.5s` 完成全部 4 檔。
    *   **Agent 編輯負擔**：`.svg` 座標四捨五入至 1 位小數並於輸出前裁切至 `[-16, 1216]`，單檔控制在 ~30–120 KB；下游 agent 補點僅需讀寫前 ~15 行 `<metadata>` 與檔尾 `<g id="landmarks">`/`<g id="markers">`，無需載入完整路徑內容。
*   **Determinism & Concurrency Safety**:
    *   遵循 `Technical Plan §5 & §7` 之 `BTreeMap` 穩定鍵序與單執行緒 Phase 2 計算，確保相同快取與輸入下每次產出位元組完全一致。
    *   所有快取與輸出寫入遵循 `Technical Plan §2 & §4` 之暫存檔 RAII 清理與單檔不覆寫原子提交，防止多執行緒／多行程競態損壞檔案。
*   **Security & Privacy**:
    *   無需帳密或 API key，不儲存任何憑證；外部請求全走 HTTPS（`rustls-tls`）且僅傳送粗粒度 `(z, x, y)` 圖磚座標，不將原始精確 GPS 查詢字串外傳第三方。
    *   繁中字型首次下載強制比對編譯期鎖定之完整 SHA-256 digest；`rasterize` 強制停用 `usvg` 外部資源解析並設 `10 MB` 檔案上限（詳見 `Technical Plan §6`）。
*   **Rollout & Rollback**:
    *   本工具為獨立新專案（`/opt/repo/bitternbites/render-maps`），既有 `render-map-2nd` skill 與 `/tmp/osm_*` 快取維持原狀不遷移。
    *   若 v1 遇未支援輸入格式或 OpenFreeMap 中斷，使用者可獨立改用舊版 `render-map-2nd`（惟舊版不具備 v1 的海岸線多邊形與 7cm 實體印刷字級保證）。

## Risks & Mitigations

| 風險項目 | 影響與失效模式 | 緩解與控制措施 |
| --- | --- | --- |
| **OpenFreeMap 服務中斷或每週快照輪替（HTTP 404/410）** | 免費第三方服務無商業 SLA；舊 `<version>` 過期會讓新地點抓取失敗。 | 實作 HTTP 404/410 自動刷新一次 `tilejson.json` 並確保單次 `render` 同版本（§4）；已快取地點完全零網路運作（CUJ 2）；長期擴充保留 `--mvt-url`／`.pmtiles` 選項。 |
| **OpenMapTiles 台灣圖層覆蓋假設未實證** | `wetland`、`sand`、台北捷運高架／地下段或冷門景點在 `z14` 可能與預期屬性不同或遭上游過濾。 | 列為實作前必跑前置檢查（實測八里 `25.1676167, 121.4200611` `z14` `.pbf` 實際欄位並修正對照表）；遺漏之冷門景點由 CUJ 3 agent 依 SVG `<metadata>` 補點。 |
| **OSMF 光柵圖磚限流（HTTP 403/429）阻斷主產圖** | 抓取 25–36 張驗證底圖圖磚時若遭限流，未隔離會連帶中止核心 `.svg`/`.png` 產出。 | 嚴守 `Semaphore(2)`、合規 `User-Agent` 與 `Retry-After` 重試；v1 即提供 `--no-verify` 讓使用者在 OSMF 受限時直接產出核心地圖。 |
| **XDG 快取長期無上限成長** | 跨版本 `<version>/` 目錄與多地點圖磚長期堆積佔用磁碟空間。 | 每次刷新 `tilejson.json` 成功切換新 `<version>` 後自動刪除舊 `<version>/` 目錄；快取路徑集中於 `$XDG_CACHE_HOME/render-maps/v1/` 供使用者隨時安全清空重建。 |
| **`rasterize` 載入外部／經編修 SVG 的安全風險** | 惡意或異常編修之 `.svg` 可能透過 `<image href="file://...">` 讀取本機檔案，或以超大檔／XML 實體造成資源耗盡。 | 鎖定 `usvg::Options::resources_dir = None`、不註冊外部資源解析器，並設輸入 SVG 上限 `10 MB`（§6）。 |
| **MVT 與 OSM 快取時間戳偏移與高密度標籤截斷** | 向量與光柵圖磚於不同週快取可能使 50/50 疊合出現微小道路改建差異；台北鬧區超過 `6+6` 標籤配額會省略次要景點。 | 提供 `--refresh` 同步更新兩組圖磚；標籤採確定性權重排序並於 `-v` 記錄捨棄清單，必要時由 CUJ 3 補回特定地標。 |

## Additional Resources

*   上游概念簡報（已歸檔於本機）：`/home/redbug312/文件/egm/render-maps/concepts_brief.md`
*   作者本機參考範例（非規範性視覺對照，所有規範字級與色票已自足於 `Technical Plan §5`）：
    *   海岸／八里挖子尾：`/home/redbug312/圖片/maps/2026-12-07/openstreetmap.theme.json`、`/home/redbug312/圖片/maps/2026-12-07/2026-12-07-osm-qx20-square.png`
    *   既有 Python 原型（對照與回退用，不修改）：`/home/redbug312/.gemini/config/skills/render-map-2nd/SKILL.md`

## Future Improvements

*   **擴充輸入格式（v2）**：支援 Google Maps 短網址（`maps.app.goo.gl` redirect 解析）、長網址 `@lat,lon` / `!3d!4d`、本機照片 EXIF GPS 與 GPX 軌跡點。
*   **多來源 MVT 切換與離線 `.pmtiles` 支援**：引入 `--mvt-url` 或本機 `.pmtiles` 讀取器，降低對單一 OpenFreeMap 端點的長期依賴。
*   **分色捷運路線**：若未來導入台北捷運路線名稱／顏色對照表或改讀額外軌道資料，可進一步還原紅／藍／綠／橘／黃多色路線。

--------------------------------------------------------------------------------

## Detailed Implementation Plan

### Phased Execution & Checkpoints

為確保增量可編譯與可驗證，實作切為 5 個階段，每階段須通過退出門檻才進入下一階段：

1.  **Phase 0（前置實測與凍結資料）**：於獨立實測取得並鎖定 `NotoSansCJKtc-Regular.otf`（`Sans2.004` raw URL）之完整 64 字元 `FONT_SHA256`；抓取並查驗八里海岸（`25.1676167, 121.4200611`）實際 OpenFreeMap `z14` `.pbf` 圖層屬性（含自然分類與水域）；凍結 `.pbf` 與 `< 100 KB` 子集測試字型 `tests/fixtures/fonts/test-cjk-subset.otf`。**退出門檻**：`FONT_SHA256` 鎖定、八里圖層對照確認、fixtures 入庫。
2.  **Phase 1（骨架與基礎模組）**：建立 `Cargo.toml`、`Cargo.lock`、`.gitignore`、`src/error.rs`、`src/style.rs`、`src/input.rs`、`src/projection.rs`、`src/cache.rs`。**退出門檻**：`cargo test --lib` 通過 URL 解析、`validate_stem`、投影換日線／OSM 邊界與 `StagedTempFile` 單元測試。
3.  **Phase 2（離線向量管線）**：實作 `src/mvt.rs`、`src/classify.rs`、`src/geometry.rs`、`src/layout.rs`、`src/svg_emit.rs`。**退出門檻**：離線餵入八里 `.pbf` 與子集字型產出有效 `.svg`，通過孔洞保留、度數 2 拼接、`DriftMetrics.max_px <= 2.5`、`[-16, 1216]` 裁切與 `xml_escape` 單元測試。
4.  **Phase 3（純 Rust 光柵化、疊合驗證與 `rasterize` CLI）**：實作 `src/rasterize.rs`、`src/verify.rs` 及 `run_rasterize`。**退出門檻**：通過 `paint-order="stroke"` 像素測試、`usvg` 絕對路徑／`> 10 MB` 安全阻斷、無 `font-family` 繁中渲染、`pHYs 17143 px/m`、24-bit RGB 合成與 `rasterize --osm --overlay` 測試。
5.  **Phase 4（非同步抓取、`render` 兩階段編排、文件與完整回歸）**：實作 `src/fetch.rs`、`src/lib.rs`、`src/main.rs`、`README.md` 與完整 `tests/integration_tests.rs`。**退出門檻**：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`（含本地 `TcpListener` HTTP mock）與實網八里人工 E2E 全數通過。

### Target Files to Create/Modify

#### 1. `Cargo.toml` & `Cargo.lock` (Create)

*   **Type / Scope**: Rust Package Manifest & Dependency Specification（`Cargo.lock` 鎖定精確版本並納入版控）
*   **Proposed Changes**:
    *   定義套件 `render-maps`（`edition = "2021"`、`rust-version = "1.80"`），提供執行檔 `src/main.rs` 與函式庫 `src/lib.rs`。
    *   宣告經 MSRV `1.80` 驗證之明確 `major.minor` 純 Rust 依賴（不宣告冗餘 `image` 與 `ttf-parser`、`usvg`/`tiny-skia` 直接沿用 `resvg` re-export）：`clap = { version = "4.5", features = ["derive"] }`、`url = "2.5"`、`tokio = { version = "1.40", features = ["rt-multi-thread", "macros", "sync", "time", "net"] }`、`reqwest = { version = "0.12", default-features = false, features = ["rustls-tls", "gzip"] }`、`flate2 = "1.0"`、`serde = { version = "1.0", features = ["derive"] }`、`serde_json = "1.0"`、`sha2 = "0.10"`、`hex = "0.4"`、`mvt-reader = "2.3"`、`geo = "0.28"`、`geo-types = "0.7"`、`i_overlay = "1.9"`、`rustybuzz = "0.18"`、`resvg = "0.44"`、`png = "0.17"`、`tracing = "0.1"`、`tracing-subscriber = { version = "0.3", features = ["env-filter"] }`、`thiserror = "2.0"`；`dev-dependencies` 加入 `tempfile = "3.13"`。

#### 2. `.gitignore` (Create)

*   **Type / Scope**: Git Ignore Rules
*   **Proposed Changes**:
    *   忽略 `/target`、暫存原子寫入殘檔（`*.tmp.*`）與本機測試輸出圖目錄（`tmp-verify/`），保留 `Cargo.lock` 與 `tests/fixtures/` 受版本控制。

#### 3. `README.md` (Create)

*   **Type / Scope**: Project Overview & CLI Usage Documentation
*   **Proposed Changes**:
    *   記載系統架構、兩個子命令（`render` 與 `rasterize`）完整旗標用法、XDG 快取路徑結構、SVG `schema_version="1"` `<metadata>` 給下游 agent 補點的 EPSG:3857 換算公式與 XML 範本，以及 `cargo test` 驗證命令。

#### 4. `src/error.rs` (Create)

*   **Type / Scope**: Typed Domain Error & Structured Diagnostic Module
*   **Proposed Changes**:
    *   定義 `RenderError` 列舉（`thiserror`），涵蓋 `InvalidInput`、`DeferredInputFormat`、`Network`、`FontIntegrity`、`CacheIo`、`OutputExists`、`MvtDecode`、`SvgRasterize`。
    *   實作 `RenderError::stage(&self) -> &'static str`、`RenderError::target(&self) -> String`（URL、檔案路徑或圖磚座標）與 `RenderError::hint(&self) -> String`，供 `main.rs` 統一透過 `tracing::error!(stage = ..., target = ..., hint = ..., error = %err, "render-maps failed")` 寫入 `stderr`。

#### 5. `src/style.rs` (Create)

*   **Type / Scope**: Compile-Time Locked Palette, Print, Geometry & Font Constants
*   **Proposed Changes**:
    *   集中定義全部跨模組常數：
        *   **畫布與縮放**：`CANVAS_PX: u32 = 1200`、`PHYSICAL_MM: f64 = 70.0`、`PNG_PHYS_PPM: u32 = 17143`、`DEFAULT_ZOOM: u8 = 15`、`MIN_ZOOM: u8 = 14`、`MAX_ZOOM: u8 = 16`、`MAX_MVT_ZOOM: u8 = 14`、`MVT_MARGIN_PX: f64 = 128.0`、`CLIP_MARGIN_PX: f64 = 16.0`、`MAX_SVG_BYTES: u64 = 10 * 1024 * 1024`。
        *   **色票與線寬**：`LAND = "#E8E4DC"`（`LAND_RGB: [u8; 3] = [0xE8, 0xE4, 0xDC]`）、`WATER = "#B4C8D0"`、`FOREST = "#B8C7B2"`、`GRASSLAND = "#D7DEC7"`、`PARK = "#C7D8C5"`、`WETLAND = "#CFD5BD"`、`BEACH = "#E0D5BC"`、`ROAD_MOTORWAY = "#F8F6F1"`（`10.0 px`）、`ROAD_PRIMARY = "#F5F3EE"`（`8.0 px`）、`ROAD_SECONDARY = "#EFECE5"`（`5.0 px`）、`WATERWAY_RIVER/CANAL/STREAM = 10.0/8.0/4.0 px`、`TRANSIT = "#5B8A72"`（`6.0 px`）、`TEXT = "#666560"`、`TEXT_HALO = "#F5F3EE"`、`ACCENT = "#B85A4D"`（`MARKER_HALO_OPACITY = 0.22`）。
        *   **排版與幾何門檻**：`LABEL_FONT_PX = 42.0`、`LANDMARK_FONT_PX = 40.0`、`TEXT_HALO_WIDTH = 8.0`、`LANDMARK_BADGE_R = 26.0`、`LANDMARK_BADGE_STROKE = 2.5`、`LANDMARK_DOT_R = 9.0`、`MARKER_HALO_R = 34.0`、`MARKER_RING_R = 16.0`、`MARKER_DOT_R = 10.0`、`MAX_LABELS = 6`、`MAX_LANDMARKS = 6`、`SAFE_EDGE_PX = 24.0`、`MIN_NATURAL_AREA_PX2 = 220.0`、`MIN_WATER_AREA_PX2 = 80.0`、`RDP_HARD_EPS_PX = 1.0`、`RDP_NATURAL_EPS_PX = 1.5`、`MAX_SMOOTH_DRIFT_PX = 2.5`。
        *   **字型與端點**：`OPENFREEMAP_TILEJSON_URL = "https://tiles.openfreemap.org/planet"`、`FONT_FILENAME = "NotoSansCJKtc-Regular.otf"`、`FONT_FAMILY = "Noto Sans CJK TC"`、`FONT_URL = "https://github.com/notofonts/noto-cjk/raw/Sans2.004/Sans/OTF/TraditionalChinese/NotoSansCJKtc-Regular.otf"`（raw git tag URL），以及 Phase 0 實測鎖定之完整 64 字元十六進位 `FONT_SHA256 = "dce08bd4fd91aa8aa76ed8fea4b694c2dfb8550f67871e326843212ddbeb88b4"`。

#### 6. `src/input.rs` (Create)

*   **Type / Scope**: Input URL Parser, Stem Validator & Deferred-Format Guard
*   **Proposed Changes**:
    *   定義 `Coord { lat: f64, lon: f64 }` 與 `parse_google_maps_url(raw: &str) -> Result<Coord, RenderError>`。
    *   使用 `url::Url` 解析 `https://www.google.com/maps?q=loc:<lat>,<lon>`（容許 `http://`、省略 `www.`、`%2C`/`%3A` URL 編碼與額外無害 query 參數）；驗證有限浮點值域 `(-85.05112878..=85.05112878)` 與 `(-180.0..=180.0)`。
    *   偵測 `maps.app.goo.gl`、`goo.gl/maps`、`/@`、`!3d`/`!4d`、`.gpx` 與常見圖片副檔名時回傳 `RenderError::DeferredInputFormat`。
    *   實作 `validate_stem(stem: &str) -> Result<&str, RenderError>`（拒絕空字串、`/`、`\`、`..`、開頭 `.` 與控制字元）與 `default_stem(coord: Coord, zoom: u8) -> String`（格式 `map-<lat6>-<lon6>-z<zoom>`）。

#### 7. `src/projection.rs` (Create)

*   **Type / Scope**: EPSG:3857 Web Mercator Math, Tile Grid & Relative Integer Coordinate Mapper
*   **Proposed Changes**:
    *   定義 `TileCoord { z: u8, x: u32, y: u32 }`（實作 `Ord`/`Eq`）與 `Viewport { center: Coord, zoom: u8, width: u32, height: u32, origin_world_x: f64, origin_world_y: f64 }`。
    *   定義 `TileGridSpan { z: u8, tx_min_unwrapped: i64, ty_min: u32, cols: u32, rows: u32, tiles: Vec<(i64, u32, TileCoord)> }`：對換日線水平座標以 `tx.rem_euclid(1 << z)` 捲繞取得 `TileCoord.x`、垂直以 `0..(1 << z)` 夾緊，並以相對原點 `(rel_tx = tx_unwrapped - tx_min_unwrapped, rel_ty = ty - ty_min)` 映射至正規化整數網格座標 `(rel_tx * 4096 + scaled_local_x, rel_ty * 4096 + scaled_local_y)`（座標值域永小於 `65,536`，安全落於 `i_overlay::IntPoint<i32>` `±2^30` 內且保持跨換日線相鄰性）。
    *   提供 `latlon_to_world_px`、`world_px_to_latlon`、`Viewport::mvt_grid(margin_px)`（`z_mvt = zoom.min(14)`）、`Viewport::osm_grid()`（涵蓋 `[floor(origin / 256.0) ..= floor((origin + 1200.0) / 256.0)]` 之 `+1 px` 雙線性邊界並回傳 `(dx, dy)`）以及 `Viewport::grid_int_to_viewport_px(gx, gy) -> (f64, f64)`。

#### 8. `src/cache.rs` (Create)

*   **Type / Scope**: XDG Base Directory Versioned Atomic Cache & RAII Staging
*   **Proposed Changes**:
    *   定義 `CacheStore { root: PathBuf }`，`CacheStore::from_env()` 依 XDG 規範解析非空 `XDG_CACHE_HOME/render-maps/v1` 或回退 `HOME/.cache/render-maps/v1`。
    *   定義帶 `Drop` 自動刪檔守衛之 `StagedTempFile`（統一命名 `<path>.tmp.<pid>.<atomic_seq>`，無 `<tid>`），提供：
        *   `commit_replace(self, fsync: bool) -> Result<(), RenderError>`：需要時呼叫 `sync_all()`（圖磚快取 `fsync = false`，字型與使用者輸出 `fsync = true`）後 `fs::rename()`。
        *   `commit_no_clobber(self, fsync: bool) -> Result<(), RenderError>`：優先以 `fs::hard_link` + `fs::remove_file` 原子不覆寫提交（遇 `AlreadyExists` 回傳 `RenderError::OutputExists`）；若底層檔案系統（如 exFAT/FUSE）回傳 `EPERM`/`EOPNOTSUPP`，記錄 `tracing::debug!` 並回退前置存在性檢查＋`rename`。
    *   提供路徑方法（`tilejson_path`、`mvt_tile_path`、`osm_tile_path`、`font_path`）、壞檔刪除與 `prune_stale_mvt_versions(active_version)`（僅於顯式 `--refresh` 時呼叫，保護其他已快取地點的離線 CUJ 2）。

#### 9. `src/fetch.rs` (Create)

*   **Type / Scope**: Async HTTP Client (`reqwest` + `tokio`), Per-Host Semaphore Pool & Font Provisioner
*   **Proposed Changes**:
    *   定義 `Fetcher` 封裝 `reqwest::Client`（`rustls-tls`、`User-Agent: render-maps/<version> (+https://github.com/bitternbites/render-maps)`、`connect_timeout(10s)`、`read_timeout(30s)`、`timeout(60s)`）與兩個 `Arc<tokio::sync::Semaphore>`（OpenFreeMap 上限 `4`、OSMF 上限 `2`）。
    *   實作 `async fn fetch_with_retry(&self, url: &str, sem: &Semaphore)`：支援 HTTP 429/5xx 依 `Retry-After` 與指數退避最多重試 3 次，支援 `tokio::try_join!` 協作取消。
    *   提供三個非同步方法：
        *   `async fn ensure_font(&self, cache: &CacheStore) -> Result<Arc<Vec<u8>>, RenderError>`：若本地字型快取存在則於 `spawn_blocking` 驗證 SHA-256（壞檔記錄 `tracing::warn!`、刪除並觸發一次重抓）；首次／重抓下載 `FONT_URL` 後於 `spawn_blocking` 比對 `FONT_SHA256`，**不符即硬失敗回傳 `RenderError::FontIntegrity` 且不寫入快取**，通過才以 `commit_replace(true)` 原子寫入並回傳 `Arc<Vec<u8>>`。
        *   `async fn fetch_mvt_tiles(&self, cache, tiles, refresh) -> Result<BTreeMap<TileCoord, Vec<u8>>, RenderError>`：抓取或讀取 `OPENFREEMAP_TILEJSON_URL` 解析 `<version>`（`tiles[0]` 路徑版號段，缺省回退 `SHA-256(tiles[0])` 前 12 字元十六進位）；若任何未快取 `.pbf` 回傳 **HTTP 404/410**，記錄 `tracing::warn!`、重抓一次最新 `tilejson.json` 並以新 `<version>` 重新抓取本次所需**全部**圖磚；損壞快取 `.pbf` 記錄警告、刪除並重抓一次；若 `refresh == true` 則於成功後呼叫 `prune_stale_mvt_versions`。
        *   `async fn fetch_osm_tiles(&self, cache, tiles, refresh) -> Result<BTreeMap<TileCoord, Vec<u8>>, RenderError>`：以 `Semaphore(2)` 抓取並以 `png::Decoder` 驗證合法 256×256 PNG 後以 `commit_replace(false)` 快取；壞快取檔警告刪除並重抓一次。

#### 10. `src/mvt.rs` (Create)

*   **Type / Scope**: Single-Pass MVT Decoder (Relative Integer Grid & `BTreeMap` Attributes)
*   **Proposed Changes**:
    *   實作透明 gzip 偵測與解壓（檢查魔術位元組 `0x1f 0x8b` 後用 `flate2::read::GzDecoder`）。
    *   單趟解碼（`mvt_reader::Reader`）：依目標圖層白名單直接跳過非繪製圖層（如 `building`、`housenumber`、`aeroway`）；於解碼邊界即把 `mvt-reader` 回傳之屬性 `HashMap` 轉存為確定性 `BTreeMap<String, String>`；所有多邊形／折線／點幾何維持於正規化相對整數網格座標系（`norm_extent = 4096`，**不於此階段投影為 `f64`**），點地物嚴格過濾於圖磚內界 `[0, extent)`。

#### 11. `src/classify.rs` (Create)

*   **Type / Scope**: Table-Driven OpenMapTiles Classifier, Normalizer & Deterministic POI Ranker
*   **Proposed Changes**:
    *   定義固定 OpenMapTiles 白名單與排除表：
        *   `natural-zones` 固定 z-order 枚舉：`Forest`（`landcover.class=wood`）→ `Grassland`（`landcover.class=grass`）→ `Park`（`park.class ∈ {national_park, nature_reserve}` 與 `landuse.class ∈ {park, cemetery, garden}`）→ `Wetland`（`landcover.class=wetland`）→ `Beach`（`landcover.class=sand`）。
        *   `water`：`water`（排除 `intermittent=1` 與 `brunnel=tunnel`）；`waterway`（`class ∈ {river, canal, stream}`，排除 `intermittent=1`、`brunnel=tunnel`、`dock`/`ditch`）。
        *   `roads` 固定 z-order：`Secondary` → `Primary` → `Trunk` → `Motorway`（`transportation`，排除 `ramp=1`、`brunnel=tunnel` 短涵洞與 `service`）。
        *   `transit`：`transportation`（`class=transit`、`subclass ∈ {subway, light_rail}`，排除 `service`；Phase 0 實測校正台北高架／地下段）。
        *   `labels`：`water_name`（`class ∈ {ocean, sea, bay, river, lake}`）與 `place`（`class ∈ {island, archipelago}`）。
        *   `landmarks`：`poi`（`class ∈ {park, nature_reserve, museum, attraction, viewpoint, monument, castle, beach, stadium, harbor}`）、`mountain_peak` 與具名稱之 `park`（多邊形以視口裁切後之 `geo::InteriorPoint` 作為錨點）。
    *   語系優先序 `name:zh-Hant` → `name:zh` → `name:zh-Hans` → `name`；去重鍵採正規化規則（`trim()` + 連續空白折疊為單一空格 + ASCII 轉小寫），同名候選保留距視口中心最近者。
    *   確定性排序鍵 `(class_priority, upstream_rank.unwrap_or(u32::MAX), dist_to_center_px, name)`，固定 `class_priority` 權重：`nature_reserve=1, park=2, beach/peak=3, museum/attraction/viewpoint=4, historic/monument/castle=5, other=6`。

#### 12. `src/geometry.rs` (Create)

*   **Type / Scope**: Integer-Grid `i_overlay` Union, Degree-2 Stitching, Bounded Smoothing & Viewport Clipper
*   **Proposed Changes**:
    *   **整數網格多邊形聯集與孔洞保留**：於相對整數圖磚網格對 6 個多邊形群組裁除 tile buffer（`[0, 4096]`）並以 `i_overlay` 執行 2D 布林聯集，完整保留外環與內孔（如河中沙洲／湖心島，輸出為單一複合 `<path fill-rule="evenodd">`）；完成聯集後透過 `Viewport::grid_int_to_viewport_px` 轉為 `f64` 視口座標並過濾碎塊（`< 220 px²` 自然／`< 80 px²` 水體）。
    *   **共享邊界 degree-2 跨磚折線拼接**：裁至圖磚內界後，僅拼接同時滿足（a）端點位於共享圖磚邊界上、（b）同圖層拓撲度數為 2、（c）同 `(layer, class, subclass, brunnel)`、（d）距離 `≤ 1.5 px` 且切線夾角 `≤ 45°` 之線段。
    *   **誤差受限向心 Catmull-Rom 與原始頂點量測**：先做 RDP（`geo::Simplify`：水體／道路／軌道 `1.0 px`、自然區塊 `1.5 px`），再以向心 Catmull-Rom（`α = 0.5`，開放折線虛擬端點 `p_{-1} = 2p_0 - p_1`、`p_n = 2p_{n-1} - p_{n-2}`）轉三次貝茲。每段於 `t ∈ {0.25, 0.5, 0.75}` 直接量測相對於**未簡化原始拼接／聯集 MVT 頂點**之最大偏移；超過 `2.5 px` 時依確定性序列縮減張力（`0.5 -> 0.25 -> 0.125 -> 直線段`）；計算 `DriftMetrics { max_px, p95_px, max_meters }`，其中 `max_meters = max_px * (156543.03392 * cos(center_lat_rad) / 2^zoom)`。
    *   **輸出前視口裁切**：將所有多邊形與折線裁切至 `[-16.0, 1216.0]` 後交給 `svg_emit`。

#### 13. `src/layout.rs` (Create)

*   **Type / Scope**: `rustybuzz` Text Shaping & Deterministic 2D Collision Layout
*   **Proposed Changes**:
    *   使用 `rustybuzz::Face::from_slice(&font_bytes, 0)` 與 `rustybuzz::shape` 實算任意繁中／ASCII 單行字串（不換行）在 `42 px`／`40 px` 下之真實塑形寬高，碰撞盒每側外擴 `4 px`（涵蓋 `8 px` 白色光暈描邊）。
    *   實作 `CollisionPlacer`：預留主定位點保留盒（中心 `(600, 600)`、半徑 `34 + 6 = 40 px`）與四邊 `24 px` 安全邊界；依序排 `#labels`（上限 6）與 `#landmarks`（上限 6）。
    *   鎖定 4 方向候選偏移 `(dx, dy, text_anchor)`（以徽章半徑 `r=26` + 間距 `12 px` 計算）：`below: (0, +r+12+th/2, "middle")`、`above: (0, -(r+12+th/2), "middle")`、`right: (+r+12, 0, "start")`、`left: (-(r+12), 0, "end")`，並統計 `LayoutReport` 捨棄原因。

#### 14. `src/svg_emit.rs` (Create)

*   **Type / Scope**: Pure-Rust Deterministic SVG Serializer
*   **Proposed Changes**:
    *   實作 `xml_escape(s: &str) -> Cow<'_, str>`（轉義 `&`, `<`, `>`, `"`, `'`）套用於所有動態地名與屬性。
    *   區分座標精度：`<metadata>` 中之 `center_lat`/`center_lon` 採 `{:.7}`、`origin_world_x/y` 採 `{:.1}`，其餘所有畫布路徑與圖示座標採 `{:.1}`。
    *   前 ~15 行輸出 `<metadata id="render-maps-meta">`（含 `xmlns:render-maps="https://bitternbites.dev/ns/render-maps/v1"` 與完整 13 個屬性）；依固定 8 層輸出 `<g id="background">` → `<g id="natural-zones">` → `<g id="water">`（內含 `<g id="water-areas">`、`fill-rule="evenodd"` 與 `<g id="waterways">`）→ `<g id="roads">` → `<g id="transit">` → `<g id="labels">` → `<g id="landmarks">` → `<g id="markers">`，鎖定 `paint-order="stroke"`、`dominant-baseline="central"` 與 `stroke-linecap/linejoin="round"`。

#### 15. `src/rasterize.rs` (Create)

*   **Type / Scope**: Hardened Pure-Rust `resvg` Rasterizer & 24-bit RGB `pHYs` PNG Encoder
*   **Proposed Changes**:
    *   實作 `read_svg_bounded(path: &Path) -> Result<String, RenderError>`：讀取前檢查 `fs::metadata(path)?.len() <= MAX_SVG_BYTES`（`10 MB`）。
    *   實作 `rasterize_svg_to_rgb(svg_str: &str, font_bytes: &[u8]) -> Result<Vec<u8>, RenderError>`：建立空 `resvg::usvg::fontdb::Database`（禁止 `load_system_fonts()`），僅載入 `font_bytes` 並綁定 `set_sans_serif_family`、`set_serif_family`、`set_monospace_family` 至 `"Noto Sans CJK TC"`；設定 `opt.font_family = "Noto Sans CJK TC".into()`、`opt.resources_dir = None` 且顯式覆寫 `opt.image_href_resolver.resolve_string = Box::new(|_, _| None)` 與 `opt.image_href_resolver.resolve_data = Box::new(|_, _, _| None)`；渲染至 `1200×1200` `Pixmap` 後以 `#E8E4DC` 合成轉為 24-bit RGB（`1200×1200×3`）。
    *   實作 `encode_png_with_phys(rgb: &[u8], width: u32, height: u32, ppm: u32) -> Result<Vec<u8>, RenderError>`：使用 `png::Encoder`（`ColorType::Rgb`、`BitDepth::Eight`、`Compression::Fast`），顯式寫入 `PixelDimensions { xppu: ppm, yppu: ppm, unit: Unit::Meter }`。

#### 16. `src/verify.rs` (Create)

*   **Type / Scope**: Decoupled OSM Basemap Stitcher & Pure Synchronous 50/50 Overlay Blender
*   **Proposed Changes**:
    *   實作 `build_osm_basemap_rgb(tiles, grid, dx, dy) -> Result<Vec<u8>, RenderError>`：直接以 `png::Decoder`（免 `image` crate）解碼快取之 256×256 OSM PNG 轉 RGB 拼接，並以明確亞像素雙線性內插迴圈（對每目標像素 `(x, y)` 取樣 `(x + dx, y + dy)` 四鄰像素權重混合並夾緊於拼接緩衝範圍）裁切為 `1200×1200×3` RGB。
    *   實作純同步函式 `blend_overlay_50_50(rendered_rgb: &[u8], osm_rgb: &[u8]) -> Result<Vec<u8>, RenderError>`（驗證長度皆為 `1200 * 1200 * 3`，逐位元組計算 `((a as u16 + b as u16 + 1) / 2) as u8`）；供 `render` 與 `rasterize --osm --overlay` 共用，兩張 PNG 各自呼叫 `encode_png_with_phys`。

#### 17. `src/lib.rs` & `src/main.rs` (Create)

*   **Type / Scope**: Two-Phase Async Pipeline Orchestrator & CLI Entrypoint
*   **Proposed Changes**:
    *   `src/lib.rs`：
        *   定義 `pub enum FontSource<'a> { CachedLocked, InMemory(&'a [u8]) }` 與內部無網路核心入口 `render_from_tiles(...)`、`rasterize_with_font(...)` 供離線測試注入子集字型。
        *   實作 `async fn run_render(args)`：驗證輸入與 `--name` → 檢查目標檔覆寫保護 → **Phase 1**（`tokio::try_join!` 並行執行 `ensure_font`（回 `Arc<Vec<u8>>`）、`fetch_and_build_mvt_geometry` 及未帶 `--no-verify` 時之 `fetch_and_crop_osm_basemap`）→ **Phase 2**（單一 `spawn_blocking` 依序執行 `layout` → `svg_emit` → `rasterize_svg_to_rgb` → 選用 `blend_overlay_50_50` 與 PNG 編碼）→ 以 `StagedTempFile` 依序單檔原子提交（未帶 `--force` 走 `commit_no_clobber`、帶 `--force` 走 `commit_replace(true)`；跨檔最佳努力，失敗清理未提交暫存檔並由 `tracing::error!` 回報已提交路徑）。
        *   實作 `async fn run_rasterize(args)`：`read_svg_bounded` → `ensure_font` → `spawn_blocking` 執行 `rasterize_svg_to_rgb` 與（當提供 `--osm` + `--overlay` 時）`png::Decoder` 驗證 `1200×1200` OSM PNG 並呼叫 `blend_overlay_50_50` → 依 `--force` 走單檔原子提交。
    *   `src/main.rs`：以 `clap` 定義 `render`（含 `--no-verify`、`--zoom 14..=16`、`--refresh`、`--force`）與 `rasterize`（含 `--out`、`--force`、以 `requires` 成對綁定之 `--osm`/`--overlay`），設定 `-v`/`-q` 互斥（`conflicts_with`）；啟動 `#[tokio::main]`、初始化 `tracing_subscriber` 至 `stderr`，失敗時由 `tracing::error!(stage, target, hint, error)` 輸出並回傳 `ExitCode::FAILURE`（`1`）。

#### 18. `tests/fixtures/` & `tests/integration_tests.rs` (Create)

*   **Type / Scope**: Offline Frozen Fixtures & Comprehensive Automated Verification Suite
*   **Proposed Changes**:
    *   `tests/fixtures/` 目錄結構：
        *   `tests/fixtures/fonts/test-cjk-subset.otf`（`< 100 KB`，由 `NotoSansCJKtc-Regular.otf` 子集化，含 ASCII 與八里及測試字串所需字形）。
        *   `tests/fixtures/bali_coastal/mvt/openfreemap/fixture/<z>/<x>/<y>.pbf`（`25.1676167, 121.4200611`）；OSM 底圖與疊合測試改用記憶體動態合成 256×256 PNG 圖磚（避免將 50–72 張二進位 PNG 納入 Git）。
    *   `tests/integration_tests.rs` 覆蓋 17 類全離線自動化測試（另設 1 項 `#[ignore]` 實網字型 SHA-256 測試）：
        1.  URL 解析、延後格式拒絕（短網址、`!3d!4d`、`.gpx`、越界座標）、`--zoom` 越界拒絕（`13`/`17`）與 `--name` 路徑穿越拒絕（`../x`、`a/b`、`.hidden`）。
        2.  XDG 路徑解析、`StagedTempFile` Drop 清理、`commit_no_clobber` 與損壞快取復原測試。
        3.  八里海岸離線 E2E 測試：驗證 4 檔產出、八里海洋像素為 `#B4C8D0`、PNG 為 24-bit RGB 且 `pHYs` 為 `17143 px/m`。
        4.  **位元組確定性測試**：同一 fixture 連跑兩次，斷言 `.svg` 與 3 張 `.png` SHA-256 完全一致。
        5.  **幾何契約測試**：斷言相對原始頂點 `DriftMetrics.max_px <= 2.5`、共享邊界 degree-2 拼接 vs. T 字路口不誤接、多邊形孔洞（`evenodd`）保留，以及所有輸出座標皆落於 `[-16, 1216]`。
        6.  **`resvg` `paint-order="stroke"` 像素測試**：驗證文字光暈正確繪於**文字填色下層**（不遮蓋字體筆畫），且省略 `font-family` 之繁中 `<text>` 仍正確渲染。
        7.  **Agent 後編輯閉環測試**：解析 `<metadata>` 反算第二座標、於 `<g id="markers">` 插入標記、執行 `rasterize --force --osm ... --overlay ...`，驗證 PNG 尺寸、`pHYs`、新紅點與更新後疊合圖；並驗證單傳 `--osm` 缺 `--overlay` 失敗。
        8.  **安全隔離與覆寫保護測試**：未帶 `--force` 重跑已存在任一目標輸出檔須回 `OutputExists` 且不修改原 `.svg`；`rasterize` 須拒絕 `> 10 MB` SVG 並阻斷 `<image href="/etc/passwd"/>` 與 `file://` 本機讀取。
        9.  **`--no-verify`、本地 HTTP Mock（`tokio::net::TcpListener`）測試**：驗證 `--no-verify` 僅產 2 檔且零 OSM 請求；驗證 OpenFreeMap HTTP 404/410 單次自癒整批重抓、429/5xx 退避重試、`--refresh` 繞過快取並回收舊版目錄，以及新下載字型 SHA-256 不符硬中止 `FontIntegrity`。

### Verification Plan

*   **Phase 0 Pre-Implementation Check**:
    *   實測下載 `FONT_URL` 計算 `sha256sum` 鎖定 `FONT_SHA256`，並查驗八里 `z14` `.pbf` 實際欄位後凍結 fixtures。
*   **Compilation/Build**:
    ```bash
    cargo build --release
    ```
*   **Unit & Integration Tests（全離線，使用凍結 `.pbf`＋`< 100 KB` 子集字型與合成 OSM PNG）**:
    ```bash
    cargo test
    ```
*   **Static Analysis & Formatting**:
    ```bash
    cargo fmt --all -- --check
    cargo clippy --all-targets -- -D warnings
    ```
*   **Test Coverage Requirement**:
    ```bash
    cargo llvm-cov --lib --tests
    ```
    *   核心模組（`input`、`projection`、`classify`、`geometry`、`layout`、`svg_emit`、`rasterize`、`verify`）line coverage 目標 ≥ 85%，且上述離線整合測試全數通過。
*   **Manual E2E Verification（實網冷／溫啟動 + 7cm 人工目視對齊）**:
    1.  執行八里海岸實網冷啟動測試：
        ```bash
        cargo run --release -- render 'https://www.google.com/maps?q=loc:25.1676167,121.4200611' --out-dir ./tmp-verify/bali --name bali -v
        ```
    2.  目視核對三張正方形 PNG（`<stem>.png`、`<stem>-osm.png`、`<stem>-overlay.png`）並檢查 `-v` 日誌確認 `DriftMetrics.max_px <= 2.5`、八里台灣海峽陸海正確、繁中文字清晰無 `□□□` 與無重疊。
    3.  於第二輸出目錄實測溫快取重跑耗時（驗證 `≤ 1.5s`）與位元組一致（`sha256sum` 比對）：
        ```bash
        cargo run --release -- render 'https://www.google.com/maps?q=loc:25.1676167,121.4200611' --out-dir ./tmp-verify/bali-warm --name bali -v
        ```
    4.  驗證 CUJ 3 補點與覆寫保護：手動於 `./tmp-verify/bali/bali.svg` 的 `<g id="markers">` 追加一點，先執行不帶 `--force` 確認回傳 `exit code 1`，再執行：
        ```bash
        cargo run --release -- rasterize ./tmp-verify/bali/bali.svg --force --osm ./tmp-verify/bali/bali-osm.png --overlay ./tmp-verify/bali/bali-overlay.png -v
        ```
        確認重繪 PNG 與更新後疊合圖保留字型、`435 DPI` `pHYs` 與精準新標記位置。

--------------------------------------------------------------------------------

<!-- Provenance: Indicates initial structural drafting via EGM. -->

*Drafted with EGM*
