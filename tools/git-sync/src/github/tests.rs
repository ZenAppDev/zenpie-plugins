use std::cell::RefCell;
use std::collections::VecDeque;

use super::*;

struct MockIo {
    replies: RefCell<VecDeque<(u16, Value)>>,
    requests: RefCell<Vec<(String, String)>>,
    storage: RefCell<BTreeMap<String, Vec<u8>>>,
}

impl MockIo {
    fn new(replies: Vec<(u16, Value)>) -> Self {
        Self {
            replies: RefCell::new(replies.into()),
            requests: RefCell::new(Vec::new()),
            storage: RefCell::new(BTreeMap::new()),
        }
    }
}

impl GitHubIo for MockIo {
    fn http_json(
        &self,
        method: &str,
        url: &str,
        _headers: Vec<Value>,
        _body: Option<&Value>,
        _timeout_ms: u32,
    ) -> Result<(u16, Value, Value), PluginError> {
        self.requests
            .borrow_mut()
            .push((method.to_string(), url.to_string()));
        let (status, body) = self
            .replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected http call");
        Ok((status, Value::Null, body))
    }

    fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
        self.storage.borrow().get(key).cloned()
    }

    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        self.storage
            .borrow_mut()
            .insert(key.to_string(), data.to_vec());
        Ok(())
    }

    fn storage_delete(&self, key: &str) {
        self.storage.borrow_mut().remove(key);
    }
}

fn sha(ch: char) -> String {
    ch.to_string().repeat(40)
}

fn target() -> GitHubTarget {
    GitHubTarget {
        owner: "MCapricorns".into(),
        repo: "config-zenpie".into(),
        branch: "main".into(),
    }
}

#[test]
fn rejects_public_repository() {
    let io = MockIo::new(vec![(
        200,
        json!({"private": false, "default_branch": "main", "permissions": {"push": true}}),
    )]);
    let err = verify_private_repo(&io, &target(), "ghp_test123").expect_err("public rejected");
    assert_eq!(err.code, "capability-denied");
    assert!(err.message.contains("公开仓库"));
}

#[test]
fn bootstraps_empty_repo_and_pushes_atomically() {
    let init_sha = sha('1');
    let gitignore_sha = git_blob_sha1(DEFAULT_GITIGNORE.as_bytes());
    let tree_sha = sha('4');
    let commit_sha = sha('5');

    let io = MockIo::new(vec![
        (
            200,
            json!({"private": true, "default_branch": "main", "permissions": {"push": true}}),
        ),
        (409, json!({"message": "Git Repository is empty."})),
        (201, json!({"commit": {"sha": init_sha}})),
        (
            200,
            json!({"truncated": false, "tree": [{"path": ".gitignore", "type": "blob", "sha": gitignore_sha}]}),
        ),
        (201, json!({"sha": tree_sha})),
        (201, json!({"sha": commit_sha})),
        (200, json!({"object": {"sha": commit_sha}})),
    ]);

    let mut files = BTreeMap::new();
    files.insert("manifest.json".into(), b"{\"schema_version\":1}\n".to_vec());
    let res = commit_and_push(
        &io,
        &CommitPushParams {
            target: &target(),
            token: "ghp_test123",
            base_commit: None,
            files: &files,
            message: "sync: init",
        },
    )
    .expect("push ok");
    assert_eq!(res.commit.as_deref(), Some(commit_sha.as_str()));
    assert!(!res.non_fast_forward);
    assert_eq!(res.uploaded_blobs, 1);
    assert_eq!(res.reused_blobs, 0);

    let cached = read_tree(&io, &target(), "ghp_test123", &commit_sha, true).expect("cached");
    assert!(cached.cached);
    assert_eq!(
        cached.files.get("manifest.json").map(Vec::as_slice),
        Some(&b"{\"schema_version\":1}\n"[..])
    );
}

#[test]
fn reuses_unchanged_blobs_and_reports_non_fast_forward_on_422() {
    let base_sha = sha('a');
    let unchanged_bytes = b"{\"v\":1}\n".to_vec();
    let unchanged_blob_sha = git_blob_sha1(&unchanged_bytes);
    let tree_sha = sha('d');
    let commit_sha = sha('e');

    let io = MockIo::new(vec![
        (
            200,
            json!({"private": true, "default_branch": "main", "permissions": {"push": true}}),
        ),
        (200, json!({"object": {"sha": base_sha}})),
        (
            200,
            json!({
                "truncated": false,
                "tree": [
                    {"path": "gateway/router.json", "type": "blob", "sha": unchanged_blob_sha}
                ]
            }),
        ),
        (201, json!({"sha": tree_sha})),
        (201, json!({"sha": commit_sha})),
        (422, json!({"message": "Update is not a fast forward"})),
    ]);

    let mut files = BTreeMap::new();
    files.insert("gateway/router.json".into(), unchanged_bytes);
    files.insert("gateway/policy.json".into(), b"{\"p\":2}\n".to_vec());

    let res = commit_and_push(
        &io,
        &CommitPushParams {
            target: &target(),
            token: "ghp_test123",
            base_commit: Some(&base_sha),
            files: &files,
            message: "sync: update",
        },
    )
    .expect("nff result");
    assert!(res.non_fast_forward);
    assert!(res.commit.is_none());
    assert_eq!(res.reused_blobs, 1);
    assert_eq!(res.uploaded_blobs, 1);
}
