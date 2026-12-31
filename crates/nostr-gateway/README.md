# nostr-gateway

Nostr ingress／delivery の独立 binary。`nostaro watch` 子プロセスの JSONL を V3 `said` へ写し、coreからの`reply`／`say`をNostrへ投稿する。Bearer を持たない。core crate の wire DTO に依存しない。

## 起動 ABI

```text
nostr-gateway daemon /path/to/daemon.json
nostr-gateway instance /path/to/placement.json
nostr-gateway settings /path/to/daemon.json 0.0.0.0:8794
```

`daemon` はgateway専用SQLite、ローカルadmin UDS、instance childのreconcileを所有する。daemon 自身は core に接続しない（`core_socket` は子に渡すだけ）。reconcile は設定が変わった instance の子を止めて起動し直す。core には事前の登録も provision も無い（D-1099）。`instance` はplacementに従ってcore UDSへ接続し、`hello` で instance id と agent id を名乗り（core が instance を見つけるか作る）、watch childを起動する。`daemon` と `instance` は HTTP listen と server proxy を作らない（設定画面は別プロセスの `settings` が引数の bind で listen する）。

```json
{
  "database_path": "/var/lib/opencrab-nostr/gateway.db",
  "admin_socket": "/run/opencrab/nostr-admin.sock",
  "core_socket": "/run/opencrab/gate.sock",
  "child_binary": "/usr/local/bin/nostr-gateway",
  "placement_dir": "/var/lib/opencrab-nostr/placements",
  "nostaro_bin": "/usr/local/bin/nostaro",
  "attachment_outbox_root": "/var/lib/opencrab/attachments/outbox",
  "reconcile_millis": 1000
}
```

`attachment_outbox_root` と `reconcile_millis`（既定 1000）は省略できる。知らないキーがあると起動しない。daemon は env `OPENCRAB_SECRET_MASTER_KEY`（DB 内の nsec を暗号化する鍵）を必須とする。admin UDSは0600で、秘密鍵を応答へ含めない。

`NOSTARO_SECRET_KEY` は起動時に process env から除去し、watch child env にだけ渡す。argv・log・status・config に出さない。

## placement

`http_bind` は置かない。`core_socket` は絶対 path。`nostaro_bin` は nonempty。instance ごとに UDS 1 本。instance は `instance_id` / `agent_id` / `address`（core の session key）/ `config_b64`（gateway だけが読む設定。core には送らない）。canonical config は relays / filter / self_pubkey / `name` / watches / access と optional `delivery_mode` / `search_relays`（`search_notes` が問い合わせる NIP-50 リレー。空なら relays。投稿用のリレーは NIP-50 に答えないことが多いので、検索を使うなら検索対応のリレーを入れる）/ `author_name_max_chars`（会話の発言者名に使う、相手が名乗る名前の最大文字数。省略時 30、1〜100、範囲外は設定エラー）。`name` は必須（空なら fail-loud）。秘密を含めない。

default(メンション)車線は常設。watch は追加車線。同じ `address` の binding 1 枚を共有する。
メンション車線の nostaro argv は `--match=any` に加え、instance config の `name` を `--keyword`、`self_pubkey` を `--npub`（p タグ対象）として付ける。kind は 1 と 7。hex pubkey の keyword は付けない（本文 substring にならない）。`--no-mention-only` は付けない。条件ゼロの空網にはしない。この車線の said は `route=immediate`（束ね待ちしない）。`beyond_self` は false。
watch child は core の UDS への接続が成り立ってから起動する（D-1099 で bind は無くなった）。切断で child を止め、読取済み未送信は破棄して再送しない。
`SaidOutcome` は Accepted / NotAdmitted / Disconnected / WireErr を記録し、`store_error` / `bad_request` はカウンタに残す。turn 実行中の said は core の session queue 32 に積む。`PostRefuse::Busy`（`said refused; binding busy`）はキュー満杯の応答にだけ使う。
watch の有効フィルタは `filter_json`。アンカー `beyond_self` は watch 設定値（`!p_self` の代用はしない）。
タイムライン車線の Bundle は `interval_secs` ごとに flush する。`max_items` は 1 周期の上限件数（省略時 50）。超過分は新しい方から `max_items` 件を残し、古い分は捨てる。捨てた件数は warn と `bundle_discarded` カウンタに残す（会話本文には出さない）。manifest / `bundle_id` / `count` / `[NOSTRBUNDLE/V1 …]` は残した分だけ。

### watch の正本と設定（D-1092）

- watch の正本は instance ごとの保存ファイル `nostaro-watches-<instance_id>.json`（core socket と同じディレクトリ・mode 0600）。core の DB には持たない。
- 保存ファイルが無い初回起動だけ、配置 `config_b64` の `watches` を種にして書き出す（1 度だけの移行。以後は配置の `watches` を読まない）。
- エージェントは宣言能力 `watch_list` / `watch_set` / `watch_delete` で読み書きする（owner のみ。`watch_list` は read_only、ほかは state_change）。範囲（interval 60〜86400 秒・authors 最大 2000・keywords 最大 32・kinds は 1/6/7）を外れた値は状態を変えずに拒否する。
- 変更は保存と同時に watch 車線だけを作り直して即時に効く（say consumer とフォロー反映は止めない）。ファイルが外から書き換えられた場合（設定画面・手編集）は 2 秒ごとの再読込で反映する。
- 設定画面: 下の「設定画面（D-1097）」の watch 欄。検証は能力と同じ。
- 間隔は実行中に変わりうるので、車線をまたぐ dedup の TTL は許される最大間隔（86400 秒）の 2 倍＋余裕で取る。

### 読む能力（D-1118）

`resolve` / `read_author_notes` / `read_timeline` / `read_thread` / `search_notes`。すべて `dispatch=inline`・`effect=read_only` で、結果は同じターンで返る。

- 参照の解釈は `refs.rs` の 1 か所。会話の短縮参照（core が origin / hex へ解決）に加え、`note1` / `nevent1` / `npub` / `nprofile`、その `nostr:` URI、64 桁 hex を受ける。`reply` / `reaction` / `repost` の `event`、`say` の `user` も同じ解釈で、read_* が返す `note1…` をそのまま渡せる。
- nostaro を `--out <tmp> --out-format json` で起こし（`timeline --author` / `timeline --follows-only` / `search --relay` / `get --with-refs` / `get --ancestors --replies` / `profile show`、件数・名前は `--with-counts` / `--with-names`）、JSON を `read_render.rs` で短い本文にする: 作者（petname → display_name → name の順で最初にある名前と npub）・時刻(UTC)・返信/リポスト/リアクション数・本文（一覧は 150 書記素で切る。resolve と read_thread は全文）・画像 URL・`note1…`。
- 既定 limit 8・最大 100。`next_cursor` は満杯のページの最も古い `created_at - 1`（nostaro の `--until`）。満杯でなければ空。
- `resolve` は投稿なら返信先・スレッドの最初・引用（`q` タグと本文の `nostr:note…` / `nostr:nevent…`）を id 付きで返し、ユーザーなら自分が付けた `petname`（あれば）と kind:0 の各項目を返す（kind:0 の中の `petname` は相手が書いたものなので出さない）。64 桁 hex は投稿を先に探し、無ければ pubkey として読む。
- 失敗（nostaro の非ゼロ・timeout・見つからない）は副作用が無いので `Rejected`。

### petname と発言者名（D-1201）

petname は自分のフォローリスト（kind:3）に載せる、フォロー中の相手への呼び名。公開され、誰でも見られる。フォローを外すと消える。

- 能力 `petname`（許可する相手・dispatch・effect は `follow` と同じ）: `user`（u番号 / npub / nprofile / hex）と `name`、または `users: [{user, name}]`（最大 100 件。中の `user` に u番号は使えない）。削除は、`user` なら `remove: true`（core は任意の引数の空文字を落とすので `name: ""` は届かない）、`users` の中なら `name` を空文字にする。全件を検証してから `nostaro petname set --from-file <0600 の一時ファイル>` を 1 回だけ起こす。結果は `published` / `changed` / `unchanged` / `not_following`。nostaro の非ゼロ・timeout・読めない結果は `Indeterminate`。
- `follow` / `unfollow` / `petname` は kind:3 を読んで書き直すので、instance ごとに 1 つずつ実行する。順番待ちは各実行の timeout に含めない。
- petname は `nostaro following` の定期取得（300 秒ごと）で得て、取得に失敗したら前の値を残す。上の 3 つの能力が公開したかもしれないときは、返事を待たせずに取り直す。`petname` の結果はその場で反映する。
- said の `author_label`: petname → watch JSON の `author_name` → なし。`author_name` は `author_name_max_chars` 文字で切って「…」を付ける。切ってから、改行・制御・不可視・双方向制御の文字と前後の空白を除く（先に除くと、長い空白の後ろに仕込まれた文が出てくる）。petname は設定では切らない。どちらも core の上限 100 文字に収め、何も残らなければ名前なしで送る。

## 写像

- origin: `nostr:event:v1:{lane}:{event_id}`。`lane` は `default` または `watch:{id}`
- **車線をまたぐ dedup**: 1 event_id は最初に握った車線だけが `said` する（instance 単位の TTL 付き seen セット）。あるイベントがメンション条件と watch 条件の両方に当たると default/watch の両車線が同じ event_id を吐くが、origin は車線名を含むため下流 gate では別メッセージになり会話重複・二重ターンを生む——そこを埋める。即時送出は送る直前に握り、bundle は flush の window 確定後・manifest 構築の前に握って落とす（`bundle_id`/`count`/`origins` を実送信分と一致させる）。gate の per-origin dedup は同一車線の再購読を潰すのでここは車線間だけを見る。TTL は最大 watch `interval_secs` の 2 倍以上（下限 600s）で、即時送出したメンションと interval 後に flush される bundle の窓を跨ぐ。落とした件数は `deduped` カウンタに残す
- 本文先頭: 版付きアンカー `[NOSTRGATE/V1 {…}]`（key 順固定）
- Bundle の次行: `[NOSTRBUNDLE/V1 [origin…]]`（index 順。coordinator が最初の非重複 member で全 origin を照合する）。flush の各 member は `post_said_receipt`（Accepted 後も次 origin を送る）
- その下: 採取 §3 の履歴本文 renderer
- kind 4/1059 が現れたら `route=immediate`（Discard は core）
- inbound originを引き継ぐ`say`はそのeventへの`reply`として投稿する
- reply targetのないheartbeat／bundle由来の`say`はstandalone postとして投稿する

## 検収

`cargo test -p opencrab-nostr-gateway`

## 関連

- 線の契約: core リポジトリの `docs/design/external-gate.md`（食い違うときは core のコードが正）
- V3 client: `opencrab-gate-client`

## 設定画面（D-1097）

`nostr-gateway settings <daemon.json> <bind>` を別プロセスで起動する（本番は `0.0.0.0:8794`、Tailscale から開く）。状態を持たず、daemon の admin socket（mode 0600）を通して読み書きする。gateway の DB にある全 instance を列挙し、暗黙に 1 つを選ばない。

| HTTP | 内容 | admin op |
|---|---|---|
| `GET /` | 画面 | – |
| `GET /api/instances` | 全 instance の設定とアクセス（秘密なし） | `list` + `get` |
| `POST /api/instances/{id}/config` | `{relays, name, filter, search_relays?, author_name_max_chars?}`。省いた `?` の項目と `self_pubkey` は保持 | `set_config` |
| `POST /api/instances/{id}/access` | `{owner, trusted_users, followees, co_agents}`。hex / npub / nprofile を hex に正規化 | `set_access` |
| `POST /api/instances/{id}/key` | `{nsec}`（書き込み専用。`self_pubkey` を同じ世代で更新） | `set_key` |
| `POST /api/instances/{id}/generate-key` | `{prefix, overwrite: true}`。`nostaro vanity --json` で生成し、停止状態で保存 | `generate_key` |
| `POST /api/instances/{id}/enabled` | `{enabled}` | `set_enabled` |
| `GET/POST /api/instances/{id}/watches`、`POST …/watches/delete` | instance ごとの `nostaro-watches-<id>.json`。初回は instance の config の watches を種にする（child と同じ） | – |

- 設定の変更は desired generation を上げて `pending` に戻すので、daemon の reconcile（既定 1 秒）が子を作り直す。どのプロセスも手で再起動しない。
- 秘密（nsec）は応答・ログ・URL に出さない。表示は「設定済み／未設定」だけ。
- 無い instance は HTTP 404。不正な値は状態を変えずに 400。
