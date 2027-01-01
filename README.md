# RDP Tabs

以 Rust 撰寫的分頁式 RDP 連線管理工具。遠端桌面直接顯示在視窗的分頁內，
連線引擎是 [IronRDP](https://github.com/Devolutions/IronRDP)，不呼叫 `mstsc.exe`。

（同層的 `rdp-manager` 是另一套以 `mstsc.exe` 連線的工具，兩者資料互相獨立。）

## 編譯與執行

```powershell
cargo run --release
```

執行檔位於 `target\release\rdp-tabs.exe`，已包含 VC++ 執行階段，複製單一檔案到其他 64 位元的
Windows 10／11 即可使用（N 版需要另外安裝 Media Feature Pack）。

release 版以縮小 exe 為主（設定在 `Cargo.toml` 的 `[profile.release]`），完整編譯需要數分鐘；平常開發請用 `cargo run`。
畫面只用 Windows 內建的 DirectX 12 繪製，不含 Vulkan 與 OpenGL。

編譯音訊元件需要 CMake；`.cargo/config.toml` 已指向 Visual Studio 2026 Build Tools 附帶的版本，
換電腦編譯時請修改該路徑，或設定環境變數 `CMAKE`。

## 功能

- 連線清單：群組、搜尋、備註、複本；匯入 `.rdp` 與 JSON（含 `rdp-manager` 匯出的檔案）
- 我的最愛（在連線上按右鍵加入）與最近使用的 8 筆，顯示在清單最上方
- 多選：一次修改多筆連線的群組、帳號、密碼與選項，或一次刪除
- 自動備份：每次修改前備份設定，可從「匯入／匯出」→「還原備份」復原
- 與他人共用連線：匯出全部或單一群組，可選擇連同密碼匯出成加密檔（`.rdptabs`）
- 分頁連線，遠端解析度跟隨視窗大小，或使用固定解析度（放不下時縮小顯示）
- 遠端的字太小時可調整縮放比例：連線後按標題列的「縮放」，或在連線設定與批次編輯中指定。
  預設跟隨本機的縮放比例
- 剪貼簿（文字、圖片、檔案）、聲音、`/admin`
- 主機支援時自動重新連線
- 連線測試：檢查這台電腦連不連得到主機的連接埠，區分「通」、「被拒絕」、「逾時」與查不到名稱。
  可從標題列、連線的右鍵選單或「連線已中斷」畫面開啟，也能測 SQL Server 等其他服務
- 「清單」、「連線測試」、分頁與工具鈕都在標題列，不另外佔用一列；分頁對齊遠端畫面，空白處可拖曳視窗、雙擊放大
- 全螢幕：滑鼠移到最上緣會出現工具列
- 自動更新：啟動時查詢新版，標題列出現「有新版本」時按下即可更新

| 快速鍵（遠端畫面有焦點時） | 作用 |
| --- | --- |
| `Ctrl+Alt+End` | 對遠端送出 `Ctrl+Alt+Del` |
| `Ctrl+Alt+Enter` 或 `Ctrl+Alt+Break` | 切換全螢幕 |
| `Ctrl+Alt+PageDown`／`PageUp` | 下一個／上一個分頁 |

其他按鍵（包括 `Alt+F4`）都會送到遠端。`Win`、`Alt+Tab` 仍由本機 Windows 處理，
需要遠端的 Windows 鍵時請用工具列的「Win」。

### 縮放比例

指定比例時由主機縮放，文字清晰，但主機必須支援。較舊的 Windows 可能要先在遠端**登出**再登入才會改變，
只重新連線沒有效果；部分舊程式也可能不會放大。

連線中變更比例不會中斷連線。為了讓主機套用新的比例，解析度的高度可能會少 1 像素，畫面下緣會出現一條細黑線。
主機不支援時，會在數秒後自動以新的比例重新連線，遠端的程式不會關閉。

若選了比例卻沒有變大，請先關閉分頁再連線一次；仍然沒有變大時，請勾選「由本機放大畫面」。此時向主機要求較小的桌面再放大顯示，
任何主機都有效，但文字較模糊。

### 自動更新

每次啟動時會在背景向 GitHub 查詢一次新版，查不到時不會提示，也不影響使用。除了查詢本身，不會送出任何資料。
按下「有新版本」並確認後才會下載，下載時可以繼續使用；換好之後由您決定何時重新啟動。

舊版會留在同一個資料夾，檔名是 `rdp-tabs.old.exe`。新版有問題時，關閉程式後把它改回原本的檔名即可。
執行檔放在無法寫入的位置（例如 `Program Files`）時不能自動更新，請改從下載頁取得。

## 安全

- 資料存於 `%APPDATA%\RdpTabs`，可用環境變數 `RDP_TABS_DATA` 改變。
- 密碼以 Windows DPAPI 加密，只有同一台電腦的同一個 Windows 使用者能解開；
  以同一帳號執行的其他程式仍有能力解密。
- 自動備份位於資料夾內的 `backups`，保留最近 10 份，以及最近 14 個有修改的日子各一份。備份含有以 DPAPI 加密的密碼，
  因此已刪除的連線與舊密碼會留在備份中，直到備份過期。
- 匯出的 JSON 不含密碼。勾選「包含密碼」時整個檔案以分享密碼加密（Argon2id 導出金鑰、AES-256-GCM），
  匯入後改用對方自己的 DPAPI 保存。檔案與分享密碼請分開傳送；分享出去的密碼無法收回，只能到主機上更改。
- 伺服器憑證會先以系統信任鏈驗證。無法驗證時（多為自簽憑證）顯示 SHA-256 指紋由您確認；
  選擇記住後，憑證若改變會再次警告。等待確認時不會佔用連線，接受後才重新連線。
- TLS 交握使用 Windows 內建的 Schannel（與 mstsc 相同，最低 TLS 1.2），因此可連上只支援較舊加密套件的主機。
  這是透過 `vendor/ironrdp-tls` 的本地修改版達成，升級 IronRDP 時需一併檢視。
- 自動更新只接受以發佈金鑰（Ed25519）簽署的版本，並核對執行檔的 SHA-256。公鑰內含在程式裡，
  下載來源被動手腳時不會換上別人的程式。
- 預設強制使用 NLA。只有個別連線勾選後才允許不支援 NLA 的主機。

## 目前不支援

RD 閘道、多螢幕、磁碟機與印表機重導向、智慧卡、Microsoft Entra 登入。
設定了 RD 閘道的連線可以匯入，但會拒絕連線，不會默默改成直連。
連線測試一律是直接連線，不經過閘道。

## 測試

```powershell
cargo test
```

`tests/update.rs` 以本機的 HTTP 伺服器代替發佈儲存庫，測試簽章、下載與替換執行中的程式。
`tests/clipboard.rs` 在獨立的 window station 測試雙向複製文字，不會動到您的剪貼簿。
`tests/loopback.rs` 會在本機啟動 IronRDP 測試伺服器，實際走過 TLS、NLA、畫面、輸入與改變解析度。
想手動試用可先執行 `cargo run --example test_server`，再連到 `127.0.0.1:33890`
（測試帳號密碼在 `tests/support/mod.rs`）。

## 發佈新版

程式從 `src/update.rs` 的 `REPO` 所指的 GitHub Releases 取得更新。這個儲存庫必須維持公開，改成私有後所有人都收不到更新。

第一次發佈前產生簽章金鑰，只做一次：

```powershell
cargo run --example release -- keygen
```

公鑰寫入 `assets/update_key.pub`，需要提交；沒有公鑰時，編譯出來的程式不會檢查更新。
私鑰存於 `%USERPROFILE%\.rdp-tabs\update_key.private`，請另外備份，不要提交。私鑰遺失後無法再簽署更新，
只能換一組金鑰，並請所有人手動下載一次。

之後每次發佈：

1. 修改 `Cargo.toml` 的 `version`（格式為 `主.次.修`），執行 `cargo update --workspace` 讓 `Cargo.lock` 跟著更新，再提交這兩個檔案
2. 執行 `cargo run --example release -- pack "更新說明"`
3. 依畫面指示推送提交與標籤，再把 `target\publish` 裡的兩個檔案上傳到新的 Release。要先推送標籤，
   否則 GitHub 會把標籤打在當時的 `main`。不要勾選 pre-release，否則程式查不到

## 程式結構

| 檔案 | 用途 |
| --- | --- |
| `src/session.rs` | 單一 RDP 連線：設定、憑證驗證、畫面累積、輸入佇列 |
| `src/view.rs` | 繪製遠端畫面、滑鼠座標換算、改變解析度、快速鍵 |
| `src/keyboard.rs` | 從 Windows 訊息取得掃描碼 |
| `src/app.rs` | 主視窗、清單、分頁、對話框 |
| `src/titlebar.rs` | 把標題列的位置讓給程式自己畫 |
| `src/trust.rs`、`src/crypto.rs` | 憑證指紋、DPAPI |
| `src/update.rs`、`examples/release.rs` | 自動更新、簽署要發佈的版本 |
| `src/backup.rs` | 設定檔的自動備份與保留規則 |
| `src/share.rs` | 加密匯出檔的格式 |
| `src/model.rs`、`src/rdpfile.rs` | 資料儲存、匯入匯出 |
