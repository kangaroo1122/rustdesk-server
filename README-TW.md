# RustDesk Server

[![build](https://github.com/kangaroo1122/rustdesk-server/actions/workflows/build.yaml/badge.svg)](https://github.com/kangaroo1122/rustdesk-server/actions/workflows/build.yaml)

本服務提供裝置註冊、連線會合與中繼轉發，支援 IPv6、加密 TCP、WebSocket 和 WebRTC 信令。配合 API 可進行登入驗證、裝置身分同步、准入審批與集中權限管理。

配套儲存庫（線上分支 `master`）

- API: [rustdesk-api](https://github.com/kangaroo1122/rustdesk-api)
- Web Admin: [rustdesk-api-web](https://github.com/kangaroo1122/rustdesk-api-web)
- Web Client: [rustdesk-web](https://github.com/kangaroo1122/rustdesk-web)

[更新日誌](CHANGELOG.md) · [管理後台截圖](#管理後台截圖)

## 映像與部署

- S6 一體映像: `ghcr.io/kangaroo1122/rustdesk-server-s6:<server-version>-api-<api-version>`

### 映像建置

- `docker-source.yml`：為 S6 映像建置 API 時，工作流程會從同一 GitHub 擁有者拉取 `rustdesk-api`、`rustdesk-api-web` 和 `rustdesk-web` 的 `master` 分支。Web 建置還會讀取 `kangaroo1122/rustdesktop` 的固定提交。`SOURCE_REPOSITORIES_TOKEN` 需要上述私有儲存庫的 Contents 讀取權限。工作流程也會建置 Classic 映像。
- `docker.yml`：使用指定版本的 API 映像組裝 S6，並建置 Classic；S6 標籤為 `<server-version>-api-<api-version>`。

原始碼建置直接使用輸入的 `image_tag`。採用 `<server-version>-api-<api-version>` 命名時，需填寫完整標籤，工作流程不會自動附加 API 版本。

### 部署範例

```yaml
 networks:
   rustdesk-net:
     external: false
 services:
   rustdesk:
     ports:
       - 21114:21114
       - 21115:21115
       - 21116:21116
       - 21116:21116/udp
       - 21117:21117
       - 21118:21118
       - 21119:21119
     image: ghcr.io/kangaroo1122/rustdesk-server-s6:latest
     environment:
       - RELAY=<relay_server[:port]>
       - ENCRYPTED_ONLY=1
       - MUST_LOGIN=Y
       - TZ=Asia/Shanghai
       - RUSTDESK_API_RUSTDESK_ID_SERVER=<id_server[:21116]>
       - RUSTDESK_API_RUSTDESK_RELAY_SERVER=<relay_server[:21117]>
       - RUSTDESK_API_RUSTDESK_API_SERVER=http://<api_server[:21114]>
       - RUSTDESK_API_RUSTDESK_KEY_FILE=/data/id_ed25519.pub
       - RUSTDESK_API_JWT_KEY=<shared-jwt-key> # API 與 Server 必須一致
     volumes:
       - /data/rustdesk/server:/data
       - /data/rustdesk/api:/app/data #将数据库挂载
     networks:
       - rustdesk-net
     restart: unless-stopped

```

- 普通镜像 [ghcr.io/kangaroo1122/rustdesk-server](https://github.com/kangaroo1122/rustdesk-server/pkgs/container/rustdesk-server)

## 管理後台截圖

截圖使用範例資料，點選圖片可查看大圖。

| 裝置管理 | HBBS 註冊表 |
| :---: | :---: |
| [![裝置管理](./readme/api.png)](./readme/api.png) | [![HBBS 註冊表](./readme/hbbs-registry.png)](./readme/hbbs-registry.png) |

<details>
<summary>通訊錄與分享</summary>

| 我的通訊錄 | 透過 Web Client 分享裝置 |
| :---: | :---: |
| [![我的通訊錄](./readme/address-book.png)](./readme/address-book.png) | [![透過 Web Client 分享裝置](./readme/web-share.png)](./readme/web-share.png) |

</details>

<details>
<summary>裝置准入與權限</summary>

| 部署審核 | 集中權限 |
| :---: | :---: |
| [![部署審核](./readme/deployment-approval.png)](./readme/deployment-approval.png) | [![集中權限](./readme/permissions.png)](./readme/permissions.png) |

</details>

<details>
<summary>連線與稽核</summary>

| 連線記錄 | 錄影管理 |
| :---: | :---: |
| [![連線記錄](./readme/connection-log.png)](./readme/connection-log.png) | [![錄影管理](./readme/recordings.png)](./readme/recordings.png) |

</details>

<details>
<summary>登入與安全</summary>

| 登入方式 | 個人中心與雙重驗證 |
| :---: | :---: |
| [![登入方式](./readme/login.png)](./readme/login.png) | [![個人中心與雙重驗證](./readme/security.png)](./readme/security.png) |

</details>

<details>
<summary>系統管理</summary>

| 使用者管理 | 伺服器指令 |
| :---: | :---: |
| [![使用者管理](./readme/users.png)](./readme/users.png) | [![伺服器指令](./readme/command_simple.png)](./readme/command_simple.png) |

</details>

更多查看 [RustDesk Api](https://github.com/kangaroo1122/rustdesk-api)

> Release、映像名稱與部署範例請參閱 [README.md](README.md) 和
> [README-EN.md](README-EN.md) 為準；下方保留的上游翻譯可能更新較慢。



<p align="center">
  <a href="#如何自行建置">自行建置</a> •
  <a href="#Docker-映像檔">Docker</a> •
  <a href="#基於-S6-overlay-的映象檔">S6-overlay</a> •
  <a href="#如何建立金鑰對">金鑰對</a> •
  <a href="#deb-套件">Debian</a> •
  <a href="#ENV-環境參數">環境參數</a><br>
  [<a href="README-EN.md">English</a>] | [<a href="README-DE.md">Deutsch</a>] | [<a href="README-NL.md">Nederlands</a>] | [<a href="README.md">简体中文</a>]<br>
</p>

# RustDesk Server Program

[![build](https://github.com/rustdesk/rustdesk-server/actions/workflows/build.yaml/badge.svg)](https://github.com/rustdesk/rustdesk-server/actions/workflows/build.yaml)

[**下載**](https://github.com/rustdesk/rustdesk-server/releases)

[**說明文件**](https://rustdesk.com/docs/zh-tw/self-host/)

[**FAQ**](https://github.com/rustdesk/rustdesk/wiki/FAQ)

自行建置屬於您自己的 RustDesk 伺服器，它是免費的且開源。

## 如何自行建置

```bash
cargo build --release
```

在 target/release 中會產生三個可執行檔。

- hbbs - RustDesk ID/會合伺服器
- hbbr - RustDesk 中繼伺服器
- rustdesk-utils - RustDesk 命令行工具

您可以在 [releases](https://github.com/rustdesk/rustdesk-server/releases) 頁面上找到更新的執行檔。

如果您需要額外功能，[RustDesk 專業版伺服器](https://rustdesk.com/pricing.html) 或許更適合您。

如果您想開發自己的伺服器，[rustdesk-server-demo](https://github.com/rustdesk/rustdesk-server-demo) 可能是一個比這個倉庫更好、更簡單的開始。

## Docker 映像檔

Docker 映像檔會在每次 GitHub 發布時自動生成並發布。我們有兩種映像檔。

### Classic 映像檔

這些映像檔是基於 `ubuntu-20.04` 建置的，僅添加了兩個主要的執行檔（`hbbr` 和 `hbbs`）。它們可在 [Docker Hub](https://hub.docker.com/r/rustdesk/rustdesk-server/) 上取得，帶有以下tags：

| 架構      | image:tag                                 |
|---------|-------------------------------------------|
| amd64   | `rustdesk/rustdesk-server:latest`         |
| arm64v8 | `rustdesk/rustdesk-server:latest-arm64v8` |

您可以使用以下指令，直接透過 ``docker run`` 來啟動這些映像檔：

```bash
docker run --name hbbs --net=host -v "$PWD/data:/root" -d rustdesk/rustdesk-server:latest hbbs -r <relay-server-ip[:port]>
docker run --name hbbr --net=host -v "$PWD/data:/root" -d rustdesk/rustdesk-server:latest hbbr
```

也可使用連接埠對映。P2P 直接連線取決於 NAT、防火牆和連接埠設定。

對於使用 SELinux 的系統，需要將 ``/root`` 替換為 ``/root:z``，以便容器正確運行。或者，也可以通過添加選項 ``--security-opt label=disable`` 完全禁用 SELinux 容器隔離。

```bash
docker run --name hbbs -p 21115:21115 -p 21116:21116 -p 21116:21116/udp -p 21118:21118 -v "$PWD/data:/root" -d rustdesk/rustdesk-server:latest hbbs -r <relay-server-ip[:port]>
docker run --name hbbr -p 21117:21117 -p 21119:21119 -v "$PWD/data:/root" -d rustdesk/rustdesk-server:latest hbbr
```

`relay-server-ip` 參數是執行這些容器的伺服器的 IP 地址（或 DNS 名稱）。如果您為 `hbbr` 使用的端口不是 **21117**，則必須使用 **可選** 的 `port` 參數。

您也可以使用 docker-compose 使用這個設定做為範例：

```yaml
version: '3'

networks:
  rustdesk-net:
    external: false

services:
  hbbs:
    container_name: hbbs
    ports:
      - 21115:21115
      - 21116:21116
      - 21116:21116/udp
      - 21118:21118
    image: rustdesk/rustdesk-server:latest
    command: hbbs -r rustdesk.example.com:21117
    volumes:
      - ./data:/root
    networks:
      - rustdesk-net
    depends_on:
      - hbbr
    restart: unless-stopped

  hbbr:
    container_name: hbbr
    ports:
      - 21117:21117
      - 21119:21119
    image: rustdesk/rustdesk-server:latest
    command: hbbr
    volumes:
      - ./data:/root
    networks:
      - rustdesk-net
    restart: unless-stopped
```

請編輯第 16 行，將其指向您的中繼伺服器 （監聽端口 21117 那一個）。 如果需要的話，您也可以編輯 volume  (第 18 和 33 行)。

（感謝 @lukebarone 和 @QuiGonLeong 協助提供 docker-compose 的設定範例）

## 基於 S6-overlay 的映象檔

這些映象檔是針對 `busybox:stable` 建置的，並添加了執行檔（hbbr 和 hbbs）以及 [S6-overlay](https://github.com/just-containers/s6-overlay)。 它們在以及這些 tags
在 [Docker hub](https://hub.docker.com/r/rustdesk/rustdesk-server-s6/) 可用：

| 架構        | version | image:tag                                    |
|-----------|---------|----------------------------------------------|
| multiarch | latest  | `rustdesk/rustdesk-server-s6:latest`         |
| amd64     | latest  | `rustdesk/rustdesk-server-s6:latest-amd64`   |
| i386      | latest  | `rustdesk/rustdesk-server-s6:latest-i386`    |
| arm64v8   | latest  | `rustdesk/rustdesk-server-s6:latest-arm64v8` |
| armv7     | latest  | `rustdesk/rustdesk-server-s6:latest-armv7`   |
| multiarch | 2       | `rustdesk/rustdesk-server-s6:2`              |
| amd64     | 2       | `rustdesk/rustdesk-server-s6:2-amd64`        |
| i386      | 2       | `rustdesk/rustdesk-server-s6:2-i386`         |
| arm64v8   | 2       | `rustdesk/rustdesk-server-s6:2-arm64v8`      |
| armv7     | 2       | `rustdesk/rustdesk-server-s6:2-armv7`        |
| multiarch | 2.0.0   | `rustdesk/rustdesk-server-s6:2.0.0`          |
| amd64     | 2.0.0   | `rustdesk/rustdesk-server-s6:2.0.0-amd64`    |
| i386      | 2.0.0   | `rustdesk/rustdesk-server-s6:2.0.0-i386`     |
| arm64v8   | 2.0.0   | `rustdesk/rustdesk-server-s6:2.0.0-arm64v8`  |
| armv7     | 2.0.0   | `rustdesk/rustdesk-server-s6:2.0.0-armv7`    |

強烈建議您使用 `multiarch` 映象檔 可以選擇使用 `major version` 或 `latest` tags。

S6-overlay 在此充當監督程序，保持兩個進程運行，因此使用此映象檔，您無需運行兩個獨立的容器。

您可以直接使用以下命令使用 `docker run` 來啟動這個映象檔：

```bash
docker run --name rustdesk-server \
  --net=host \
  -e "RELAY=rustdeskrelay.example.com" \
  -e "ENCRYPTED_ONLY=1" \
  -v "$PWD/data:/data" -d rustdesk/rustdesk-server-s6:latest
```

也可使用連接埠對映。P2P 直接連線取決於 NAT、防火牆和連接埠設定。

```bash
docker run --name rustdesk-server \
  -p 21114:21114 -p 21115:21115 -p 21116:21116 -p 21116:21116/udp \
  -p 21117:21117 -p 21118:21118 -p 21119:21119 \
  -e "RELAY=rustdeskrelay.example.com" \
  -e "ENCRYPTED_ONLY=1" \
  -v "$PWD/data:/data" -d rustdesk/rustdesk-server-s6:latest
```

或是您可以使用 docker-compose 文件:

```yaml
version: '3'

services:
  rustdesk-server:
    container_name: rustdesk-server
    ports:
      - 21115:21115
      - 21116:21116
      - 21116:21116/udp
      - 21117:21117
      - 21118:21118
      - 21119:21119
    image: rustdesk/rustdesk-server-s6:latest
    environment:
      - "RELAY=rustdesk.example.com:21117"
      - "ENCRYPTED_ONLY=1"
    volumes:
      - ./data:/data
    restart: unless-stopped
```

對於此容器映象檔，您可以使用這些環境變數，**除了**以下**環境變數**部分指定的那些。

| 環境變數           | 是否可選 | 敘述                        |
|----------------|------|---------------------------|
| RELAY          | 否    | 運行此容器的機器的 IP 地址/ DNS 名稱   |
| ENCRYPTED_ONLY | 是    | 如果設置為 **"1"**，將不接受未加密的連接。 |
| KEY_PUB        | 是    | 金鑰對中的公鑰（Public Key）       |
| KEY_PRIV       | 是    | 金鑰對中的私鑰（Private Key）      |

### HBBS 與 API 整合

在 S6 容器中設定以下變數，可啟用 API 登入驗證、裝置准入和集中權限：

```yaml
environment:
  RUSTDESK_API_INTERNAL_URL: "http://127.0.0.1:21114"
  RUSTDESK_API_CLIENT_COMPATIBILITY_INTERNAL_SECRET: "${RUSTDESK_INTERNAL_SECRET}"
```

在部署環境中將 `RUSTDESK_INTERNAL_SECRET` 設為至少 32 位元組的隨機密鑰，HBBS 與 API 使用相同值，並共用本機網路。API 位址不帶路徑或查詢參數。`RUSTDESK_API_INTERNAL_URL` 未設定或為空時預設使用 `http://127.0.0.1:21114`。未配置 `RUSTDESK_API_CLIENT_COMPATIBILITY_INTERNAL_SECRET` 時不啟用整合；密鑰非空即啟用，但不足 32 位元組會拒絕整合請求；啟用後 API 無法使用會拒絕新連線。`MUST_LOGIN=Y` 要求使用者登入。裝置原則和錄影設定請參閱 [API README（簡體中文）](https://github.com/kangaroo1122/rustdesk-api/blob/master/README.md)。

WebRTC 訊令要求 HBBS 啟用金鑰交換（`-k`），用戶端設定相符的伺服器公鑰。WebSocket 部署需提供 WSS 並保留長連線；TURN 需另外部署。1.4.9 用戶端繼續使用原連線協定。

### 在基於 S6-overlay 的 Secret 管理

您可以將金鑰對保存在 Docker volume 中，但最佳實踐建議不要將金鑰寫入文件系統；因此，我們提供了一些選項。

在容器啟動時，會檢查金鑰對的是否存在（`/data/id_ed25519.pub` 和 `/data/id_ed25519`），如果其中一個金鑰不存在，則會從環境變數或 Docker Secret 重新生成它。
然後檢查金鑰對的有效性：如果公鑰和私鑰不匹配，容器將停止運行。
如果您未提供金鑰，`hbbs` 將為您產生一個，並將其放置在默認位置。

#### 使用 ENV 存儲金鑰對

您可以使用 Docker 環境變數來儲存金鑰。只需按照以下範例操作：

```bash
docker run --name rustdesk-server \
  --net=host \
  -e "RELAY=rustdeskrelay.example.com" \
  -e "ENCRYPTED_ONLY=1" \
  -e "DB_URL=/db/db_v2.sqlite3" \
  -e "KEY_PRIV=FR2j78IxfwJNR+HjLluQ2Nh7eEryEeIZCwiQDPVe+PaITKyShphHAsPLn7So0OqRs92nGvSRdFJnE2MSyrKTIQ==" \
  -e "KEY_PUB=iEyskoaYRwLDy5+0qNDqkbPdpxr0kXRSZxNjEsqykyE=" \
  -v "$PWD/db:/db" -d rustdesk/rustdesk-server-s6:latest
```

```yaml
version: '3'

services:
  rustdesk-server:
    container_name: rustdesk-server
    ports:
      - 21115:21115
      - 21116:21116
      - 21116:21116/udp
      - 21117:21117
      - 21118:21118
      - 21119:21119
    image: rustdesk/rustdesk-server-s6:latest
    environment:
      - "RELAY=rustdesk.example.com:21117"
      - "ENCRYPTED_ONLY=1"
      - "DB_URL=/db/db_v2.sqlite3"
      - "KEY_PRIV=FR2j78IxfwJNR+HjLluQ2Nh7eEryEeIZCwiQDPVe+PaITKyShphHAsPLn7So0OqRs92nGvSRdFJnE2MSyrKTIQ=="
      - "KEY_PUB=iEyskoaYRwLDy5+0qNDqkbPdpxr0kXRSZxNjEsqykyE="
    volumes:
      - ./db:/db
    restart: unless-stopped
```

#### 使用 Docker Secret 來儲存金鑰對

您還可以使用 Docker Secret來儲存金鑰。
如果您使用 **docker-compose** 或 **docker swarm**，這很有用。
只需按照以下示例操作：

```bash
cat secrets/id_ed25519.pub | docker secret create key_pub -
cat secrets/id_ed25519 | docker secret create key_priv -
docker service create --name rustdesk-server \
  --secret key_priv --secret key_pub \
  --net=host \
  -e "RELAY=rustdeskrelay.example.com" \
  -e "ENCRYPTED_ONLY=1" \
  -e "DB_URL=/db/db_v2.sqlite3" \
  --mount "type=bind,source=$PWD/db,destination=/db" \
  rustdesk/rustdesk-server-s6:latest
```

```yaml
version: '3'

services:
  rustdesk-server:
    container_name: rustdesk-server
    ports:
      - 21115:21115
      - 21116:21116
      - 21116:21116/udp
      - 21117:21117
      - 21118:21118
      - 21119:21119
    image: rustdesk/rustdesk-server-s6:latest
    environment:
      - "RELAY=rustdesk.example.com:21117"
      - "ENCRYPTED_ONLY=1"
      - "DB_URL=/db/db_v2.sqlite3"
    volumes:
      - ./db:/db
    restart: unless-stopped
    secrets:
      - key_pub
      - key_priv

secrets:
  key_pub:
    file: secrets/id_ed25519.pub
  key_priv:
    file: secrets/id_ed25519
```

## 如何建立金鑰對

加密需要一對金鑰；您可以按照前面所述提供它，但需要一種生成金鑰對的方法。

您可以使用以下命令生成一對金鑰：

```bash
/usr/bin/rustdesk-utils genkeypair
```

如果您沒有（或不想）在系統上安裝 `rustdesk-utils` 套件，您可以使用 Docker執行相同的命令：

```bash
docker run --rm --entrypoint /usr/bin/rustdesk-utils  rustdesk/rustdesk-server-s6:latest genkeypair
```

輸出將類似於以下內容：

```text
Public Key:  8BLLhtzUBU/XKAH4mep3p+IX4DSApe7qbAwNH9nv4yA=
Secret Key:  egAVd44u33ZEUIDTtksGcHeVeAwywarEdHmf99KM5ajwEsuG3NQFT9coAfiZ6nen4hfgNICl7upsDA0f2e/jIA==
```

## .deb 套件

每個執行檔都有單獨的 .deb 套件可供使用，您可以在 [releases](https://github.com/rustdesk/rustdesk-server/releases) 中找到它們。
這些套件適用於以下發行版：

- Ubuntu 22.04 LTS
- Ubuntu 20.04 LTS
- Ubuntu 18.04 LTS
- Debian 11 bullseye
- Debian 10 buster

## ENV 環境參數

可以使用這些 ENV 參數來配置 hbbs 和 hbbr。
您可以像往常一樣指定參數，或者使用 .env 文件。

| 參數                    | 執行檔       | 敘述                                               |
|-----------------------|-----------|--------------------------------------------------|
| ALWAYS_USE_RELAY      | hbbs      | 如果設為 **"Y"**，禁止直接點對點連接                           |
| DB_URL                | hbbs      | 資料庫的路徑                                           |
| DOWNGRADE_START_CHECK | hbbr      | 降級檢查之前的延遲時間（以秒為單位）                               |
| DOWNGRADE_THRESHOLD   | hbbr      | 降級檢查的閾值（bit/ms）                                  |
| KEY                   | hbbs/hbbr | 如果設置了，將強制使用特定金鑰，如果設為 **"_"**，則強制使用任何金鑰           |
| LIMIT_SPEED           | hbbr      | 速度限制（以Mb/s為單位）                                   |
| PORT                  | hbbs/hbbr | 監聽端口（hbbs為21116，hbbr為21117）                      |
| RELAY_SERVERS         | hbbs      | 運行hbbr的機器的IP地址/DNS名稱（用逗號分隔）                      |
| RUST_LOG              | all       | 設定 debug level (error\|warn\|info\|debug\|trace) |
| SINGLE_BANDWIDTH      | hbbr      | 單個連接的最大頻寬（以Mb/s為單位）                              |
| TOTAL_BANDWIDTH       | hbbr      | 最大總頻寬（以Mb/s為單位）                                  |
