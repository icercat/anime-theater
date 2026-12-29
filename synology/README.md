# 放映室 · Synology 部署與登入

| 項目 | 設定 |
| --- | --- |
| 初始帳號 | `admin` |
| 初始密碼 | `admin` |
| App 主要網址 | https://ani.maumalo.com |
| 區網網址 | `http://NAS區網IP:18080` |
| 專案路徑 | `/volume1/docker/anime-theater` |
| 設定檔 | [docker-compose.yml](docker-compose.yml) |

**這組帳密用於初次建立帳號。** 如果 `config/state.json` 已有使用者，伺服器會沿用既有帳密。DSM 清除容器後仍可能留有這份檔案。只改 YAML 不會覆寫既有密碼。

## 在 DSM 管理

1. 先限制外網存取。放映室使用預設密碼時，外部訪客能以已知帳密登入並改密碼，播放和片庫功能則會受到限制。
2. 在 Container Manager 確認本機有 `local/anime-theater:0.1.0` 映像。若只有從 v0.1.0 匯入的原始映像，請先核對映像版本並讓 YAML 的 `image` 與該映像標籤相符。
3. 確認專案目錄下已有 `config` 和 `downloads`，服務帳號 UID、GID 均為 10001，必須能讀寫這兩個資料夾。不要覆蓋原有資料。
4. 在 Container Manager 的「專案」選取 `anime-theater`，於「YAML 設定」使用隨附檔案。若專案已移除，則以原本的資料夾新增專案。由管理員決定何時啟動。
5. 啟動後先從區網登入。請在網頁「設定」自行更改密碼，再開放外網。若需用電視從區網登入，請在 App 的「伺服器設定」清空主要網址，填入 NAS 區網位址及 `18080`。

## 舊帳號仍存在時

若確認需要重設，先停用外部入口並停止服務。備份 `config/state.json` 後，依伺服器的帳號復原流程移除 `user` 欄位，並清除舊的 `sessions` 工作階段。保留其餘資料、目錄和影片。下次啟動會使用 YAML 指定的初始帳密。

## 連線檢查

保留 `18080:8080` 讓 Web Station 和區網皆可連線。這會在 NAS 的所有介面發布 18080，請限制直接存取。Web Station 的主機名稱為 `ani.maumalo.com`，入口為 80 和 443，後端為 HTTP 18080。服務啟動後可透過 [健康檢查](https://ani.maumalo.com/healthz) 確認回應。
