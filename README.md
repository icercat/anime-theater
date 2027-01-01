# 放映室（伺服器）

放在 NAS 上的個人動漫觀影服務：搜尋 torrent、下載、線上觀看，下載途中就能開始播放。附網頁版，手機和電視 App 在 [anime-theater-client](https://github.com/icercat/anime-theater-client)。

- **搜尋**：可同時搜尋 12 個內建來源，也能加入自訂的 RSS 或 Torznab 網址。多站重複的結果會合併。
- **全季下載**：專區會列出整季合集，也能把同一字幕組的單集湊成一季，一次全部加入並排隊下載。
- **我的專輯**：網頁版按季整理片庫，第一集縮圖右上角顯示集數，散集放在最下方。點入一季可選集、續播或查中文片名。「我的影片」保留原本的檔案與下載管理功能。
- **字幕**：自動載入和影片同名的字幕檔（種子附的，或你自己放進影片資料夾、`subs` 子資料夾的），支援 Big5、GBK。MKV 內嵌的字幕和音軌可以自由切換。
- **播放**：網頁版可直接看 MKV、HEVC、FLAC 和內嵌字幕，優先選繁體中文字幕，並記住看到哪裡。
- **省記憶體**：沒有資料庫，下載和播放的資料都不放在記憶體快取。

請只下載你有權取得的內容，並遵守所在地的法律。

## 搜尋來源

在「設定 → 搜尋來源」可分別開關各站。手機與電視共用伺服器的清單。變更設定後，重新開啟 App 以載入最新來源。

| 範圍 | 來源 | 搜尋方式 |
| --- | --- | --- |
| 動漫 | 動漫花園（dmhy）、Nyaa.si、ACG.RIP、蜜柑計劃、萌番組、Tokyo Toshokan | 沿用原本的動漫分類和來源開關 |
| 綜合 | 1337x | 使用 [Knaben 站別篩選](https://knaben.org/api/v2/) 並再次核對站別，索引更新時間可能與原站不同 |
| 綜合 | The Pirate Bay、LimeTorrents | 分別使用公開 JSON 索引與 RSS。The Pirate Bay 空白搜尋列出影片熱門清單 |
| 跨站 | Knaben | 彙整多站資料，以資訊雜湊合併相同結果 |
| 電影 | YTS | 每個畫質和編碼版本分開列出 |
| 歐美影集 | EZTV | 劇名先交給 [TVmaze](https://www.tvmaze.com/api) 比對首個有 IMDb 編號的節目，再向 [EZTV](https://eztvx.to/api/) 查最多 100 筆。可輸入 `tt` 開頭的 IMDb 編號略過比對，或加上 `S02E03` 指定集數 |

搜尋關鍵字會傳給選定來源所使用的外部服務。選擇「全部來源」時會查詢已啟用的站台。1337x 使用 Knaben 的站別索引，與 Knaben 整體搜尋可分別開關。站台若拒絕存取或暫時無回應，其他來源仍可使用。請只取得自己有權使用的內容，並留意來源可信度。

## 安裝到 NAS

Synology Container Manager 從 GHCR 更新映像時，請參閱 [DSM 專案設定與帳號說明](synology/README.md) 及 [docker-compose.yml](synology/docker-compose.yml)。以下步驟適用於一般部署。初次啟動前先限制外網存取，避免他人以預設帳密改掉密碼。

需要能執行 Docker 的 NAS（Synology 的 Container Manager、QNAP 的 Container Station 等），x86-64 或 ARM64 處理器都可以。

1. 在 NAS 建立資料夾，例如 `/volume1/docker/anime-theater`，放入這個專案的 [`compose.yaml`](compose.yaml)。
2. 把 `PUID` 和 `PGID` 改成你在 NAS 上的帳號編號（SSH 登入後執行 `id` 可查到）。要換影片存放位置，就改 `./downloads` 那一行冒號左邊的路徑。
3. 取得映像檔，擇一：
   - **從 Release 匯入**：到 [Releases](https://github.com/icercat/anime-theater/releases) 下載符合處理器的 `anime-theater-amd64.tar.gz` 或 `anime-theater-arm64.tar.gz`，在 NAS 執行 `docker load -i 檔名`。
   - **從 GitHub 下載**：這個專案若是私人的，要先執行 `docker login ghcr.io`，密碼填有 `read:packages` 權限的 GitHub token。
4. 在該資料夾執行 `docker compose up -d`，或在 Container Manager 的「專案」選這個資料夾建立。
5. 用瀏覽器開啟 `http://NAS的位址:18080`，以 **admin / admin** 登入，然後到「設定」更改密碼。

主機連接埠預設為 `18080`。若需沿用舊版，請在 Compose 的 `.env` 內設定 `WEB_PORT=8080`。容器內仍使用 8080。

想要更快的下載速度，可在路由器把 TCP 42069 轉送到 NAS。不轉送也能用。

## 透過 Cloudflare 從外面使用

1. 在 Cloudflare 的 Zero Trust 建立一個 Tunnel，複製它的 token。
2. 在 `compose.yaml` 旁邊建立 `.env`，內容是 `TUNNEL_TOKEN=你的token`。
3. 執行 `docker compose --profile cloudflare up -d`。
4. 在 Tunnel 新增公開主機名稱，服務類型選 `HTTP`，網址填 `anime-theater:8080`。

注意事項：

- **預設密碼**：從外網進來時，如果密碼還是 admin，除了更改密碼，其他功能都不能用。
- **App 連線**：不要在這個主機名稱開啟 Cloudflare Access 或驗證挑戰（例如 Bot Fight Mode），App 無法通過那些頁面。網頁版不受影響。
- **服務條款**：Cloudflare 規定 Free、Pro、Business 方案要用指定的付費服務，才能透過它的 CDN 傳送影片（[說明](https://developers.cloudflare.com/cloudflare-one/faq/cloudflare-tunnels-faq/)）。個人自架用 Tunnel 是否算在內，說法並不一致，大量使用時帳號有被限制的風險。想避開的話，可以改用 Tailscale 或自家 VPN。
- 只有網頁和影片會經過 Cloudflare，torrent 下載不會。

## 設定

都用環境變數設定，寫在 `compose.yaml` 的 `environment`。

| 變數 | 預設 | 說明 |
| --- | --- | --- |
| `PUID`、`PGID` | 1000 | 執行身分，影響下載檔案的擁有者 |
| `ADMIN_USER`、`ADMIN_PASSWORD` | admin | 只在第一次啟動時使用 |
| `PEER_LIMIT` | 40 | 每個下載的連線數；調低更省記憶體 |
| `MAX_ACTIVE_DOWNLOADS` | 3 | 同時下載的項目數，其餘排隊；直接播放的影片不用排隊 |
| `SEED_RATIO`、`SEED_HOURS` | 1.0、0 | 每個項目完成後，上傳累計達所選內容大小即停止。0 小時表示無時間限制，比例設 0 則完成後即停 |
| `MAX_DOWNLOAD_KBPS`、`MAX_UPLOAD_KBPS` | 0 | 速度上限，0 是不限制 |
| `ALLOW_TRANSCODE` | true | 裝置不支援影片格式時由伺服器轉檔 |
| `TRANSCODE_HEIGHT` | 720 | 轉檔後的畫面高度 |
| `FFMPEG_THREADS` | 2 | 轉檔使用的執行緒數 |
| `MAX_PLAY_SESSIONS` | 2 | 網頁版可同時播放的數量 |
| `SOCKS_PROXY` | 無 | 例如 `socks5://主機:1080`，搜尋和下載都會經過它 |
| `BT_PORT`、`PORT` | 42069、8080 | 容器內的連接埠 |
| `UPNP` | false | 自動在路由器開啟 BT 連接埠，需使用 host 網路 |

忘記密碼時，先關閉外網入口並停止容器，備份 `config/state.json`。移除其中的 `user` 和 `sessions` 欄位後重新啟動，會依 `ADMIN_USER` 和 `ADMIN_PASSWORD` 建立帳號，兩者預設均為 `admin`。

## 記憶體用量

在 x86-64 電腦上實測（容器內程式的常駐記憶體）：

| 狀態 | 伺服器 | ffmpeg |
| --- | --- | --- |
| 閒置 | 6 MB | 無 |
| 搜尋六個來源 | 11 MB | 無 |
| 同時下載三部，合計約每秒 30 MB | 最高 45 MB | 無 |
| 手機或電視 App 播放 | 21 MB | 無 |
| 網頁版播放（不轉檔） | 21 MB | 約 50 MB |
| 轉檔成 720p | 21 MB | 約 180 MB |

NAS 介面顯示的數字可能更高，因為它把檔案快取也算進去；系統需要時會自動收回那部分。

## 網頁版「我的專輯」

登入後開啟 `/#albums`，依據季別、集號與檔名整理已選取的影片。專輯內會按集號排序，並可跨下載項目播放下一集。尚在解析、未選取或已合併的不同版本仍可從「我的影片」查閱。縮圖只從完成下載的影片擷取，缺少畫面時使用預設圖示。每次只執行一個縮圖工作，縮圖快取上限為 4 MiB。

「查中文片名」只在按下查詢時把片名送到 [Bangumi](https://bangumi.github.io/api/)。選用的別名保存在該瀏覽器，可隨時還原。觀看進度由伺服器保存，與手機和電視共用。

用 `node --test tests/albums.test.js` 可驗證分季、跨項目合併、選集與續播規則。

## 專輯與版本查詢

`GET /healthz` 會傳回服務名稱、識別碼與版本。登入後使用 `GET /api/torrents?files=true` 可一次取得片庫、檔案和觀看進度。省略 `files` 時仍提供精簡清單。

## 開發

```sh
cargo test
CONFIG_DIR=./config DOWNLOAD_DIR=./downloads cargo run   # 只支援 Linux，需要 ffmpeg
docker buildx build --platform linux/amd64,linux/arm64 .
```

`web/hls.light.min.js` 是 [hls.js](https://github.com/video-dev/hls.js) 1.7.5（Apache-2.0）。torrent 引擎是 [librqbit](https://github.com/ikatson/rqbit)（Apache-2.0）。
