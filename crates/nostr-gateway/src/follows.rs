//! フォローリスト（kind:3）を admission のフォロイー集合へ反映する（#698 の gateway 側実装）。
//!
//! gateway store の固定 access に、自分のフォローリストを定期取得して足す。取得に失敗したら
//! 前回値を保持する（全通しにも空にもしない）。core は関与しない。
//!
//! 同じリストに載る petname（自分が相手に付けた呼び名）もここで持つ（D-1201）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use opencrab_gate_client::wire::SaidCaller;
use tokio::process::Command;
use tokio::sync::Notify;

use crate::author_name::{label, MAX_LABEL_CHARS};
use crate::config::AccessConfig;
use crate::map::{normalize_author_id, WatchEvent};
use crate::secret::SECRET_ENV;

/// 旧 Nostr manager（#698）と同じ更新間隔。
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// 取得したフォローリスト。キーは小文字 64 桁 hex。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FollowList {
    pub followees: BTreeSet<String>,
    pub petnames: BTreeMap<String, String>,
}

struct Followed {
    access: AccessConfig,
    petnames: BTreeMap<String, String>,
    /// 自分で kind:3 を書き換えた回数。
    edits: u64,
}

/// フォローリスト更新で差し替わる、instance 内の共有状態。admission が access を、会話の
/// 発言者名が petname を読む。
pub struct FollowState {
    current: RwLock<Followed>,
    refresh: Notify,
    author_name_max_chars: usize,
}

impl FollowState {
    pub fn new(base: AccessConfig, author_name_max_chars: usize) -> Self {
        Self {
            current: RwLock::new(Followed {
                access: base,
                petnames: BTreeMap::new(),
                edits: 0,
            }),
            refresh: Notify::new(),
            author_name_max_chars,
        }
    }

    /// 今の access での受信の許可判定。
    pub fn admit(&self, event: &WatchEvent, self_pubkey: &str) -> Option<SaidCaller> {
        crate::admission::admit(event, self_pubkey, &self.read().access)
    }

    /// 会話の発言者名: 自分が付けた petname → 相手が名乗る名前。使える名前が無ければ None。
    pub fn author_label(&self, event: &WatchEvent) -> Option<String> {
        normalize_author_id(&event.pubkey)
            .and_then(|pubkey| self.petname(&pubkey))
            .and_then(|petname| label(&petname, MAX_LABEL_CHARS))
            .or_else(|| label(event.author_name.as_deref()?, self.author_name_max_chars))
    }

    /// `pubkey` は小文字 64 桁 hex。
    pub fn petname(&self, pubkey: &str) -> Option<String> {
        self.read().petnames.get(pubkey).cloned()
    }

    /// 付け替えた petname を取得を待たずに反映する。空文字は削除。
    pub fn apply_petnames(&self, changed: impl IntoIterator<Item = (String, String)>) {
        let mut current = self.write();
        for (pubkey, petname) in changed {
            if petname.is_empty() {
                current.petnames.remove(&pubkey);
            } else {
                current.petnames.insert(pubkey, petname);
            }
        }
    }

    /// 自分で kind:3 を書き換えた後に呼ぶ。定期更新を待たずに取り直させる（ここでは待たない）。
    pub fn contact_list_edited(&self) {
        self.write().edits += 1;
        self.refresh.notify_one();
    }

    /// 取得したリストへ差し替える。取得を始めてから（`edits` を読んでから）書き換えがあれば、
    /// 古いリストかもしれないので捨てて None（書き換えた側が取り直しを頼んでいる）。
    fn apply(&self, base: &AccessConfig, list: FollowList, edits: u64) -> Option<usize> {
        let access = merge_followees(base, &list.followees);
        let count = access.followees.len();
        let mut current = self.write();
        if current.edits != edits {
            return None;
        }
        current.access = access;
        current.petnames = list.petnames;
        Some(count)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Followed> {
        self.current.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Followed> {
        self.current.write().unwrap_or_else(|e| e.into_inner())
    }
}

/// store 由来の固定 access に、取得したフォロイーを足した access を作る。
pub fn merge_followees(base: &AccessConfig, fetched: &BTreeSet<String>) -> AccessConfig {
    let mut merged = base.clone();
    let mut set: BTreeSet<String> = base
        .followees
        .iter()
        .filter_map(|k| normalize_author_id(k))
        .collect();
    set.extend(fetched.iter().cloned());
    merged.followees = set.into_iter().collect();
    merged
}

/// `nostaro following --out-format json` の `{"users":[{"hex","petname"?,..}]}` を読む。
pub fn parse_following_json(raw: &str) -> anyhow::Result<FollowList> {
    let v: serde_json::Value = serde_json::from_str(raw)?;
    let users = v
        .get("users")
        .and_then(|u| u.as_array())
        .ok_or_else(|| anyhow::anyhow!("following JSON has no users array"))?;
    let mut list = FollowList::default();
    for user in users {
        let Some(hex) = user["hex"].as_str().and_then(normalize_author_id) else {
            continue;
        };
        if let Some(petname) = user["petname"].as_str().filter(|p| !p.is_empty()) {
            list.petnames.insert(hex.clone(), petname.to_string());
        }
        list.followees.insert(hex);
    }
    Ok(list)
}

pub fn following_out_path(post_config: &Path, instance_id: &str) -> PathBuf {
    post_config
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("nostaro-following-{instance_id}.json"))
}

/// 自分のフォローリストを nostaro で取得する。読むだけで署名はしない。
/// nostaro はクライアント生成に鍵を要するので、watch と同じく env でだけ渡す。
pub async fn fetch_following(
    nostaro_bin: &Path,
    config_path: &Path,
    secret: Option<&str>,
    self_pubkey: &str,
    out_path: &Path,
) -> anyhow::Result<FollowList> {
    let _ = std::fs::remove_file(out_path);
    let mut cmd = Command::new(nostaro_bin);
    cmd.arg("--config")
        .arg(config_path)
        .arg("following")
        .arg(self_pubkey)
        .arg(format!("--out={}", out_path.display()))
        .arg("--out-format=json")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(s) = secret {
        cmd.env(SECRET_ENV, s);
    }
    let status = tokio::time::timeout(FETCH_TIMEOUT, cmd.status())
        .await
        .map_err(|_| anyhow::anyhow!("nostaro following timed out"))??;
    if !status.success() {
        anyhow::bail!("nostaro following exited with {:?}", status.code());
    }
    let raw = std::fs::read_to_string(out_path)?;
    let _ = std::fs::remove_file(out_path);
    parse_following_json(&raw)
}

/// 1 回取得して反映する。失敗なら前回値を保持して warn。
pub async fn refresh_once(
    follows: &FollowState,
    base: &AccessConfig,
    nostaro_bin: &Path,
    config_path: &Path,
    secret: Option<&str>,
    self_pubkey: &str,
    out_path: &Path,
) {
    let edits = follows.read().edits;
    match fetch_following(nostaro_bin, config_path, secret, self_pubkey, out_path).await {
        Ok(list) => match follows.apply(base, list, edits) {
            Some(n) => tracing::info!(followees = n, "follow list applied to admission"),
            None => tracing::info!("follow list changed while fetching; fetching again"),
        },
        Err(e) => {
            tracing::warn!(error = %e, "follow list refresh failed; keeping previous followees and petnames");
        }
    }
}

/// 起動直後に 1 回、その後 `REFRESH_INTERVAL` ごとと、頼まれたときに更新し続ける。
pub fn spawn_refresher(
    follows: Arc<FollowState>,
    base: AccessConfig,
    nostaro_bin: PathBuf,
    config_path: PathBuf,
    secret: Option<Arc<String>>,
    self_pubkey: String,
    out_path: PathBuf,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(REFRESH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                () = follows.refresh.notified() => {}
            }
            refresh_once(
                &follows,
                &base,
                &nostaro_bin,
                &config_path,
                secret.as_ref().map(|s| s.as_str()),
                &self_pubkey,
                &out_path,
            )
            .await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(author: &str) -> WatchEvent {
        WatchEvent {
            id: "aa".repeat(32),
            pubkey: author.into(),
            npub: None,
            note_id: None,
            created_at: 1,
            kind: 1,
            content: "のすたろう".into(),
            tags: vec![],
            channel: None,
            author_name: None,
        }
    }

    fn fake_nostaro(dir: &Path, body: &str) -> PathBuf {
        let script = dir.join("fake-nostaro");
        std::fs::write(&script, body).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(&script).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&script, p).unwrap();
        script
    }

    /// 本番で起きた取りこぼし: owner だけの store access ではフォロー中の作者が落ちる。
    /// フォローリスト反映後は Agent として admission を通る。失敗時は前回値を保持する。
    #[tokio::test]
    async fn followed_author_is_admitted_after_refresh_and_kept_on_failure() {
        let _env = crate::ENV_LOCK.lock().await;
        let self_key = "11".repeat(32);
        let owner = "22".repeat(32);
        let followed = "33".repeat(32);
        let base = AccessConfig {
            owner: vec![owner.clone()],
            ..Default::default()
        };
        let shared = FollowState::new(base.clone(), 30);
        assert_eq!(shared.admit(&event(&followed), &self_key), None);

        let dir = tempfile::tempdir().unwrap();
        // 引数を検証し、--out=<path> へ following JSON を書く偽 nostaro。
        let ok = fake_nostaro(
            dir.path(),
            &format!(
                "#!/bin/sh\n[ \"$3\" = following ] && [ \"$4\" = {self_key} ] && [ \"$6\" = --out-format=json ] || exit 9\n\
                 out=${{5#--out=}}\nprintf '{{\"count\":1,\"users\":[{{\"hex\":\"{followed}\",\"npub\":\"x\",\"petname\":\"alice\"}}]}}' > \"$out\"\n"
            ),
        );
        let out = dir.path().join("following.json");
        let cfg = dir.path().join("cfg.toml");
        refresh_once(&shared, &base, &ok, &cfg, None, &self_key, &out).await;
        assert_eq!(
            shared.admit(&event(&followed), &self_key),
            Some(SaidCaller::Agent)
        );
        assert_eq!(
            shared.admit(&event(&owner), &self_key),
            Some(SaidCaller::Owner)
        );

        let failing = fake_nostaro(dir.path(), "#!/bin/sh\nexit 1\n");
        refresh_once(&shared, &base, &failing, &cfg, None, &self_key, &out).await;
        assert_eq!(
            shared.admit(&event(&followed), &self_key),
            Some(SaidCaller::Agent),
            "a failed refresh must keep the previous followees"
        );
        assert_eq!(
            shared.petname(&followed).as_deref(),
            Some("alice"),
            "a failed refresh must keep the previous petnames"
        );
    }

    #[test]
    fn parse_rejects_broken_json_and_skips_bad_entries() {
        assert!(parse_following_json("{").is_err());
        assert!(parse_following_json("{\"count\":0}").is_err());
        let ok = format!(
            "{{\"users\":[{{\"hex\":\"{}\",\"petname\":\"alice\"}},{{\"npub\":\"npub1x\"}},{{\"hex\":\"zz\"}}]}}",
            "AB".repeat(32)
        );
        let list = parse_following_json(&ok).unwrap();
        let hex = "ab".repeat(32);
        assert_eq!(list.followees, BTreeSet::from([hex.clone()]));
        assert_eq!(list.petnames, BTreeMap::from([(hex, "alice".to_string())]));
    }

    /// 頼めば次の定期更新（300 秒後）を待たずに取り直す。
    #[tokio::test]
    async fn a_requested_refresh_does_not_wait_for_the_interval() {
        let _env = crate::ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let hex = "33".repeat(32);
        let bin = fake_nostaro(
            dir.path(),
            &format!(
                "#!/bin/sh\necho run >> '{}'\nprintf '{{\"users\":[{{\"hex\":\"{hex}\",\"petname\":\"alice\"}}]}}' > \"${{5#--out=}}\"\n",
                dir.path().join("runs").display()
            ),
        );
        let follows = Arc::new(FollowState::new(AccessConfig::default(), 30));
        let refresher = spawn_refresher(
            follows.clone(),
            AccessConfig::default(),
            bin,
            dir.path().join("cfg.toml"),
            None,
            "11".repeat(32),
            dir.path().join("following.json"),
        );
        let has_petname = || async {
            for _ in 0..200 {
                if follows.petname(&hex).is_some() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            false
        };
        assert!(has_petname().await, "first fetch");
        follows.apply_petnames([(hex.clone(), String::new())]);
        assert_eq!(follows.petname(&hex), None, "an empty petname removes it");
        follows.contact_list_edited();
        assert!(has_petname().await, "requested fetch");
        refresher.abort();
    }

    #[test]
    fn the_author_label_is_the_petname_then_the_name_the_author_chose() {
        let author = "33".repeat(32);
        let follows = FollowState::new(AccessConfig::default(), 5);
        let mut event = event(&author.to_uppercase());
        assert_eq!(follows.author_label(&event), None);
        event.author_name = Some("alice in wonderland".into());
        assert_eq!(follows.author_label(&event).as_deref(), Some("alice…"));
        // petname は設定の長さでは切らない。
        follows.apply_petnames([(author.clone(), "ありすさんです".to_string())]);
        let label = follows.author_label(&event);
        assert_eq!(label.as_deref(), Some("ありすさんです"));
        // 使えない petname は無いのと同じ。
        follows.apply_petnames([(author, "\u{200B}\n".to_string())]);
        assert_eq!(follows.author_label(&event).as_deref(), Some("alice…"));
    }

    #[test]
    fn a_list_fetched_before_an_edit_does_not_undo_it() {
        let base = AccessConfig::default();
        let follows = FollowState::new(base.clone(), 30);
        let hex = "33".repeat(32);
        let list = |petname: &str| FollowList {
            followees: BTreeSet::from([hex.clone()]),
            petnames: BTreeMap::from([(hex.clone(), petname.to_string())]),
        };
        assert_eq!(follows.apply(&base, list("old"), 0), Some(1));
        follows.contact_list_edited();
        follows.apply_petnames([(hex.clone(), "new".to_string())]);
        assert_eq!(follows.apply(&base, list("old"), 0), None);
        assert_eq!(follows.petname(&hex).as_deref(), Some("new"));
        assert_eq!(follows.apply(&base, list("newer"), 1), Some(1));
        assert_eq!(follows.petname(&hex).as_deref(), Some("newer"));
    }
}
