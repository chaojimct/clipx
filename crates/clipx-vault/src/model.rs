//! Vault 条目模型：只带检索与展示所需的元数据，**永不携带秘密字段**。
//!
//! password / totp 永远走 [`crate::Vault::password`] / [`crate::Vault::totp`]
//! 现取现用（`Zeroizing<String>`），不进本结构、不进搜索索引、不进日志。

/// 一条 vault 登录条目（`bw list items` 单行映射）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultItem {
    /// `bw` 条目 id（传给 `bw get` 的唯一凭证，不展示）。
    pub id: String,
    /// 条目名（列表主行）。
    pub name: String,
    /// 用户名（列表副行；非秘密，Bitwarden 官方 UI 同样展示）。
    pub username: String,
    /// 是否含 TOTP（只记有无，不记种子）。
    pub has_totp: bool,
    /// 关联 URI 首个（匹配显示用）。
    pub uri: String,
    /// 关联的全部 URI（登录条目可绑定多个站点；首项与 `uri` 相同）。
    pub uris: Vec<String>,
    /// 是否收藏（Bitwarden favorite）。
    pub favorite: bool,
    /// 所属文件夹 id（空串 = 无文件夹）。
    pub folder_id: String,
    /// 最近修改时间原文（ISO-8601 字符串，仅用于排序/展示兜底，不解析）。
    pub revision_date: String,
}

impl VaultItem {
    /// 列表副行：`user · uri`，空段自动省略。
    pub fn subtitle(&self) -> String {
        match (self.username.is_empty(), self.uri.is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.username.clone(),
            (true, false) => self.uri.clone(),
            (false, false) => format!("{} · {}", self.username, self.uri),
        }
    }

    /// 归一化后的全部候选 host（多 URI 去重；`uri` 与 `uris` 任一来源都兼容）。
    pub fn hosts(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for raw in std::iter::once(&self.uri).chain(self.uris.iter()) {
            let h = uri_host(raw);
            if !h.is_empty() && !out.iter().any(|x| x == &h) {
                out.push(h);
            }
        }
        out
    }

    /// 前台匹配分（Quick Access 置顶用）：3 强相关 / 2 弱相关 / 0 无信号。
    /// 强相关：条目名与 exe 互含、完整 host 命中标题词元或地址栏 host；
    /// 弱相关：同可注册域 / host 子域、host 核心词整词命中 exe/标题、条目名落标题。
    /// 纯函数，不碰网络；单测锁定。
    /// `exe` 为归一化 stem（小写无后缀），`title` 为前台窗口标题；两空即 0。
    pub fn match_score(&self, exe: &str, title: &str) -> u8 {
        self.match_score_with(exe, title, &[])
    }

    /// 带自定义匹配词的版本（设置 `vault_match_words`，空格/逗号分隔）：
    /// 任一词命中标题/进程名/条目名/用户名/URI-host 即强匹配（3 分）。
    /// 解决特定页面总匹配不上的问题（中英文名对不上时手动补一词）。
    pub fn match_score_with(&self, exe: &str, title: &str, extra: &[String]) -> u8 {
        self.match_score_with_host(exe, title, "", extra)
    }

    /// 带地址栏 host 的版本（浏览器场景只传 host，不传 URL 路径/查询）；
    /// 地址栏精确 host = 3，同可注册域（如 a.example.com vs example.com）= 2。
    pub fn match_score_with_host(
        &self,
        exe: &str,
        title: &str,
        page_host: &str,
        extra: &[String],
    ) -> u8 {
        let base = self.match_score_base(exe, title, page_host);
        if base >= 3 {
            return 3;
        }
        let exe = exe.trim().to_lowercase();
        let title = title.trim().to_lowercase();
        let page = normalize_host(page_host);
        if exe.is_empty() && title.is_empty() && page.is_empty() {
            return base;
        }
        let name = self.name.to_lowercase();
        let user = self.username.to_lowercase();
        let hosts = self.hosts();
        for w in extra {
            let w = w.trim().to_lowercase();
            if w.len() <= 1 {
                continue;
            }
            if title.contains(&w)
                || exe.contains(&w)
                || (!name.is_empty() && name.contains(&w))
                || (!user.is_empty() && user.contains(&w))
                || (!page.is_empty() && page.contains(&w))
                || hosts.iter().any(|h| h.contains(&w))
            {
                return 3;
            }
        }
        base
    }

    /// 浏览器页面 host 严格匹配分：精确 host=3，同可注册域/子域=2，其余 0。
    /// 浏览器场景只信地址栏 host，绝不回落到标题/名称/弱词元或自定义弱词；
    /// 地址栏读取失败（空 host）时一律 0，自动弹出随之关闭，手动仍可搜索。
    pub fn host_match_score(&self, page_host: &str) -> u8 {
        let page = normalize_host(page_host);
        if page.is_empty() {
            return 0;
        }
        let hosts = self.hosts();
        if hosts.iter().any(|h| h == &page) {
            return 3;
        }
        if hosts.iter().any(|h| same_site(h, &page)) {
            return 2;
        }
        0
    }

    fn match_score_base(&self, exe: &str, title: &str, page_host: &str) -> u8 {
        let exe = exe.trim().to_lowercase();
        let title = title.trim().to_lowercase();
        let page = normalize_host(page_host);
        if exe.is_empty() && title.is_empty() && page.is_empty() {
            return 0;
        }
        let name = self.name.to_lowercase();
        let hosts = self.hosts();
        // 强相关：条目名与 exe 互含（保留既有行为）。
        if !name.is_empty()
            && !exe.is_empty()
            && (name.contains(&exe) || exe.contains(&name))
        {
            return 3;
        }
        if !page.is_empty() {
            // 地址栏 host 精确命中 > 同可注册域。
            if hosts.iter().any(|h| h == &page) {
                return 3;
            }
            if hosts
                .iter()
                .any(|h| same_site(h, &page))
            {
                return 2;
            }
        }
        // 标题中出现完整 host 词元 → 强；只出现子域 → 弱（同站点）。
        if hosts
            .iter()
            .any(|h| text_host_hit(&title, h) == Some(HostHit::Exact))
        {
            return 3;
        }
        if hosts
            .iter()
            .any(|h| text_host_hit(&title, h) == Some(HostHit::Subdomain))
        {
            return 2;
        }
        // 弱相关：host 核心词（可注册域首 label）整词命中 exe/标题，或名落标题。
        // 核心词必须命中**完整词元**：`open` 不能命中 `opencode-desktop`，
        // `app` 不能命中路径里的 `AppData`（2026-12-11 现场：OpenCode 里
        // 冒出 open.weixin 的两条填充建议）。
        if hosts.iter().any(|h| {
            let core = host_core(h);
            !core.is_empty() && (has_word(&exe, &core) || has_word(&title, &core))
        }) {
            return 2;
        }
        if !name.is_empty() && title.contains(&name) {
            return 2;
        }
        0
    }
}

/// 自定义匹配词切分（设置原文 → 小写词表）：逗号/空白分隔，空段丢弃。
/// 纯函数，三平台单测。
pub fn split_match_words(s: &str) -> Vec<String> {
    s.split([',', '，', ' ', '\t', '\n', '、'])
        .map(|w| w.trim().to_lowercase())
        .filter(|w| w.len() > 1)
        .collect()
}

/// 统一 URI → host 归一化：去 scheme / userinfo / 端口 / 路径 / 查询 / 片段，
/// 小写、去尾点与 `www.` 前缀；畸形或空串返回空串。IPv6 `[::1]` 保留地址本体。
pub fn uri_host(uri: &str) -> String {
    normalize_host(uri)
}

/// 地址栏文本 → 页面 host（只取 host，不保留路径/查询/标题）。
/// 支持无 scheme 的 `github.com/login`；搜索词/单裸词/伪协议一律返回 None。
pub fn host_from_address_bar(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    let candidate = if t.contains("://") {
        t.to_string()
    } else {
        format!("https://{t}")
    };
    let host = normalize_host(&candidate);
    if host.is_empty() {
        return None;
    }
    let ip_ok = host.parse::<std::net::IpAddr>().is_ok();
    if host == "localhost" || host.contains('.') || ip_ok {
        Some(host)
    } else {
        None
    }
}

fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    // 含空格/换行的畸形串（如 "not a uri"）不当 host，避免参与匹配。
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace()) {
        return String::new();
    }
    let s = trimmed.to_lowercase();
    let s = s.split("://").last().unwrap_or("");
    let s = s.split(['/', '?', '#']).next().unwrap_or("");
    let s = s.split('@').last().unwrap_or("");
    let s = if let Some(rest) = s.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        s.split(':').next().unwrap_or("")
    };
    let s = s.trim().trim_end_matches('.');
    s.strip_prefix("www.").unwrap_or(s).to_string()
}

/// 常见两级公共后缀（不引入 PSL 依赖，覆盖常见站点即可）。
const TWO_LEVEL_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn",
    "com.hk", "com.tw", "com.au", "co.jp", "co.kr", "com.sg", "com.br", "com.mx", "co.in",
    "co.nz", "co.za",
];

/// 可注册域（eTLD+1 的近似）：`login.github.com` → `github.com`，
/// `a.example.co.uk` → `example.co.uk`；IP 与单 label 原样返回。
pub fn registrable_domain(host: &str) -> String {
    let host = normalize_host(host);
    if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
        return host;
    }
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let last2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if TWO_LEVEL_SUFFIXES.contains(&last2.as_str()) && labels.len() >= 3 {
        format!("{}.{}", labels[labels.len() - 3], last2)
    } else {
        last2
    }
}

/// 两个 host 是否属于同一站点（精确或同一可注册域）。
fn same_site(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || registrable_domain(a) == registrable_domain(b)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostHit {
    Exact,
    Subdomain,
}

/// 在窗口标题里找 host 词元：`Sign in - github.com` 命中 Exact，
/// `gist.github.com - Chrome` 对 `github.com` 命中 Subdomain。
fn text_host_hit(text: &str, host: &str) -> Option<HostHit> {
    if host.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    let mut best: Option<HostHit> = None;
    for tok in lower.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')) {
        let tok = tok.trim_matches(|c| c == '.' || c == '-' || c == '_');
        let tok = tok.strip_prefix("www.").unwrap_or(tok);
        if tok.is_empty() {
            continue;
        }
        if tok == host {
            return Some(HostHit::Exact);
        }
        if tok.ends_with(&format!(".{host}")) {
            best = Some(HostHit::Subdomain);
        }
    }
    best
}

/// 词元匹配（大小写不敏感）：按非字母数字切分，整段相等才算。
/// 用于 host 核心词这类短串，避免子串误伤（`open` ⊂ `opencode`）。
fn has_word(hay: &str, needle: &str) -> bool {
    hay.split(|c: char| !c.is_alphanumeric())
        .any(|t| t.eq_ignore_ascii_case(needle))
}

/// host 核心词：可注册域首 label，长度 ≤2 视为无意义（如 `co.uk` 的 `co`）。
fn host_core(host: &str) -> String {
    let domain = registrable_domain(host);
    let core = domain.split('.').next().unwrap_or("").to_string();
    if core.len() > 2 { core } else { String::new() }
}

/// `bw list items` 数组解析：只收登录条目（`type == 1`，旧数据缺 `type` 时
/// 要求存在 `login` 对象），解析全部 URI 与收藏 / 文件夹 / 修改时间元数据。
/// 字段缺失或畸形跳过该条，不整体失败；不读取 password / totp 种子。
pub fn parse_list(json: &str) -> Vec<VaultItem> {
    let mut out = Vec::new();
    let Ok(arr) = serde_json::from_str::<serde_json::Value>(json) else {
        return out;
    };
    let Some(items) = arr.as_array() else {
        return out;
    };
    for it in items {
        let Some(id) = it.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        // type: 1 = Login；缺省兼容老 fixture，但必须有 login 对象；
        // 其余类型（2 Secure Note / 3 Card / 4 Identity / 5 SSH Key）一律丢弃。
        let type_ok = match it.get("type") {
            Some(v) if v.as_u64() == Some(1) => true,
            Some(v) if v.as_str() == Some("1") => true,
            Some(_) => false,
            None => true,
        };
        if !type_ok {
            continue;
        }
        let Some(login) = it.get("login").filter(|v| v.is_object()) else {
            continue;
        };
        let name = it
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("(no name)")
            .to_string();
        let username = login
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let has_totp = login
            .get("totp")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty());
        let mut uris: Vec<String> = Vec::new();
        if let Some(arr) = login.get("uris").and_then(|v| v.as_array()) {
            for u in arr {
                let raw = u
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .or_else(|| u.as_str())
                    .unwrap_or("")
                    .trim();
                if !raw.is_empty() && !uris.iter().any(|x| x == raw) {
                    uris.push(raw.to_string());
                }
            }
        }
        let uri = uris.first().cloned().unwrap_or_default();
        let favorite = it
            .get("favorite")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let folder_id = it
            .get("folderId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let revision_date = it
            .get("revisionDate")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        out.push(VaultItem {
            id: id.to_string(),
            name,
            username,
            has_totp,
            uri,
            uris,
            favorite,
            folder_id,
            revision_date,
        });
    }
    out
}

/// `bw status` 解析：`(server_url, user_email, status)`。
/// status ∈ unlocked | locked | unauthenticated（未知值原样返回）。
pub fn parse_status(json: &str) -> Option<(String, String, String)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let server = v
        .get("serverUrl")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let email = v
        .get("userEmail")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let status = v.get("status").and_then(|x| x.as_str())?.to_string();
    Some((server, email, status))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST_FIXTURE: &str = r#"[
        {"object":"item","type":1,"id":"uuid-1","name":"github","favorite":true,"folderId":"folder-1","revisionDate":"2026-12-01T00:00:00Z","login":{"username":"alice","password":"secret-pw","totp":"totp-seed","uris":[{"uri":"https://github.com"},{"uri":"https://gist.github.com/login","match":null},{"uri":""}]}},
        {"object":"item","type":1,"id":"uuid-2","name":"weird","login":{"username":null,"uris":[]}},
        {"object":"item","id":"","name":"noid","login":{}},
        {"object":"item","name":"missing-id","login":{}},
        {"object":"item","id":"uuid-3","type":2,"name":"note-only","notes":"hi"},
        {"object":"item","id":"uuid-4","type":2,"name":"note-with-login","login":{"username":"x","uris":[{"uri":"https://note.example.com"}]}},
        {"object":"item","id":"uuid-5","type":1,"name":"no-login"},
        {"object":"item","id":"uuid-6","type":1,"name":"string-uris","login":{"username":"bob","uris":["https://www.Example.com/a","https://example.com/a"]}},
        {"object":"item","id":"uuid-7","type":"1","name":"type-string","login":{"username":"carol","uris":"broken"}}
    ]"#;

    #[test]
    fn parse_list_keeps_only_login_items_and_all_uris() {
        let items = parse_list(LIST_FIXTURE);
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].id, "uuid-1");
        assert_eq!(items[0].username, "alice");
        assert!(items[0].has_totp);
        assert_eq!(items[0].uri, "https://github.com");
        assert_eq!(
            items[0].uris,
            vec!["https://github.com", "https://gist.github.com/login"]
        );
        assert!(items[0].favorite);
        assert_eq!(items[0].folder_id, "folder-1");
        assert_eq!(items[0].revision_date, "2026-12-01T00:00:00Z");
        assert_eq!(items[0].subtitle(), "alice · https://github.com");
        // 密码 / TOTP 种子绝不能进结构（类型层面就没有字段，编译期保证）。
        let dbg = format!("{:?}", items[0]);
        assert!(!dbg.contains("secret-pw"), "Debug 不得泄露密码占位");
        assert!(!dbg.contains("totp-seed"), "Debug 不得泄露 TOTP 种子");
        assert_eq!(items[1].id, "uuid-2");
        assert_eq!(items[1].username, "");
        assert_eq!(items[1].subtitle(), "");
        assert!(items[1].uris.is_empty());
        // 字符串数组形式的 uris 也兼容，且去重 / 保留原始大小写。
        assert_eq!(items[2].id, "uuid-6");
        assert_eq!(
            items[2].uris,
            vec!["https://www.Example.com/a", "https://example.com/a"]
        );
        assert_eq!(items[2].uri, "https://www.Example.com/a");
        assert_eq!(items[3].id, "uuid-7");
        assert!(items[3].uris.is_empty());
        // note-only / 非登录 type / 无 login 条目全部被丢弃。
        assert!(items.iter().all(|it| it.id != "uuid-3" && it.id != "uuid-4" && it.id != "uuid-5"));
    }

    #[test]
    fn parse_list_rejects_non_array_and_malformed() {
        assert!(parse_list("{}").is_empty());
        assert!(parse_list("not json").is_empty());
        assert!(parse_list("[null, 1, \"x\", {}]").is_empty());
    }

    #[test]
    fn hosts_normalize_multi_uri_and_www() {
        let it = VaultItem {
            id: "x".into(),
            name: "multi".into(),
            username: String::new(),
            has_totp: false,
            uri: "https://www.Example.com/path".into(),
            uris: vec![
                "https://www.Example.com/path".into(),
                "http://login.example.com:8443/x".into(),
                "https://example.com/other".into(),
                "not a uri".into(),
            ],
            favorite: false,
            folder_id: String::new(),
            revision_date: String::new(),
        };
        assert_eq!(it.hosts(), vec!["example.com", "login.example.com"]);
        assert_eq!(registrable_domain("login.github.com"), "github.com");
        assert_eq!(registrable_domain("a.example.co.uk"), "example.co.uk");
        assert_eq!(registrable_domain("example.com"), "example.com");
        assert_eq!(registrable_domain("http://10.0.0.5:8080/x"), "10.0.0.5");
        assert_eq!(uri_host("https://www.GitHub.com./x"), "github.com");
    }

    #[test]
    fn parse_status_fields() {
        let (server, email, status) = parse_status(
            r#"{"serverUrl":"https://vault.bitwarden.com","userEmail":"a@b.c","status":"locked"}"#,
        )
        .unwrap();
        assert_eq!(server, "https://vault.bitwarden.com");
        assert_eq!(email, "a@b.c");
        assert_eq!(status, "locked");
    }

    fn scored(name: &str, uri: &str) -> VaultItem {
        VaultItem {
            id: "x".into(),
            name: name.into(),
            username: String::new(),
            has_totp: false,
            uri: uri.into(),
            uris: if uri.is_empty() {
                Vec::new()
            } else {
                vec![uri.into()]
            },
            favorite: false,
            folder_id: String::new(),
            revision_date: String::new(),
        }
    }

    #[test]
    fn match_score_tiers() {
        let gh = scored("github", "https://github.com");
        // 强相关：名与 exe 互含。
        assert_eq!(gh.match_score("github", ""), 3);
        assert_eq!(gh.match_score("github-desktop", "x"), 3);
        // 弱相关：host 核心词落在标题里。
        assert_eq!(gh.match_score("chrome", "GitHub - Google Chrome"), 2);
        // 无信号：空上下文 / 风马牛不相及。
        assert_eq!(gh.match_score("", ""), 0);
        assert_eq!(gh.match_score("notepad", "untitled"), 0);
    }

    #[test]
    fn match_score_name_in_title_and_cjk() {
        let wx = scored("微信", "");
        assert_eq!(wx.match_score("weixin", "微信"), 2);
        assert_eq!(wx.match_score("weixin", "chat"), 0);
        // 畸形 URI 不 panic，只给低分。
        let bad = scored("note", "not a uri at all");
        assert_eq!(bad.match_score("chrome", "Google"), 0);
        // 短 host 核心词（co.uk 的 co）不算信号。
        let uk = scored("bank", "https://bank.co.uk/login");
        assert_eq!(uk.match_score("chrome", "Bank - Chrome"), 2);
        assert_eq!(uk.match_score("co", ""), 0);
    }

    #[test]
    fn host_core_matches_whole_word_only() {
        // OpenCode 的前台 exe 是 opencode-desktop：`open` 只是前缀，不能算命中。
        let wx = scored("微信开放平台", "https://open.weixin.qq.com/cgi-bin/x");
        assert_eq!(wx.match_score("opencode-desktop", "OpenCode (Rune)"), 0);
        // Windows 路径里的 AppData 不能命中 host 核心词 app。
        let app = scored("某后台", "http://app.99.protected.fun:8081/install.php");
        assert_eq!(
            app.match_score("windowsterminal", "C:\\Users\\x\\AppData\\Roaming"),
            0
        );
        // 完整词元仍然命中。
        let gh = scored("GitHub Enterprise", "https://github.com");
        assert_eq!(gh.match_score("github-desktop", ""), 2);
        assert_eq!(gh.match_score("chrome", "GitHub - Sign in"), 2);
    }

    #[test]
    fn uri_host_parsing() {
        assert_eq!(uri_host("https://github.com/a?b#c"), "github.com");
        assert_eq!(uri_host("http://10.0.0.5:8080/x"), "10.0.0.5");
        assert_eq!(uri_host("  HTTP://Example.COM/ "), "example.com");
        assert_eq!(uri_host("https://www.example.com/x"), "example.com");
        assert_eq!(uri_host("https://user:pw@login.example.com:443/x"), "login.example.com");
        assert_eq!(uri_host("https://[::1]:8080/x"), "::1");
        assert_eq!(uri_host(""), "");
        assert_eq!(host_core("github.com"), "github");
        assert_eq!(host_core("login.github.com"), "github");
        assert_eq!(host_core("co"), "");
    }

    #[test]
    fn match_score_exact_host_beats_domain_and_weak() {
        let gh = scored("GitHub", "https://github.com");
        let gist = scored("Gist", "https://gist.github.com");
        // 地址栏 host 精确命中 > 同一可注册域（子域）> 无关站点。
        assert_eq!(gh.match_score_with_host("chrome", "New Tab", "github.com", &[]), 3);
        assert_eq!(gist.match_score_with_host("chrome", "New Tab", "github.com", &[]), 2);
        assert_eq!(gh.match_score_with_host("chrome", "New Tab", "login.github.com", &[]), 2);
        assert_eq!(
            gh.match_score_with_host("chrome", "New Tab", "github.com.evil.example", &[]),
            0
        );
        // 标题里完整 host 词元为强；仅子域/核心词为弱。
        assert_eq!(gh.match_score("chrome", "Sign in · github.com"), 3);
        assert_eq!(gh.match_score("chrome", "gist.github.com - Chrome"), 2);
        // 多 URI：绑定到第二个站点的条目在对应地址栏上强命中。
        let multi = scored("Multi", "https://github.com");
        let multi = VaultItem {
            uris: vec!["https://github.com".into(), "https://gist.github.com".into()],
            ..multi
        };
        assert_eq!(
            multi.match_score_with_host("chrome", "New Tab", "gist.github.com", &[]),
            3
        );
        assert_eq!(
            multi.match_score_with_host("chrome", "New Tab", "login.github.com", &[]),
            2
        );
        // 子域条目（www 归一后）与精确 host 同级。
        let www = scored("Example", "https://www.example.com");
        assert_eq!(www.match_score_with_host("chrome", "", "example.com", &[]), 3);
        // 空上下文仍是 0，不因空 host 误报。
        assert_eq!(gh.match_score_with_host("", "", "", &[]), 0);
    }

    #[test]
    fn host_from_address_bar_strict_parsing() {
        assert_eq!(host_from_address_bar("https://github.com/a/b?q=1#x"), Some("github.com".into()));
        assert_eq!(host_from_address_bar("github.com/login"), Some("github.com".into()));
        assert_eq!(host_from_address_bar("www.Example.com"), Some("example.com".into()));
        assert_eq!(host_from_address_bar("http://localhost:3000/x"), Some("localhost".into()));
        assert_eq!(host_from_address_bar("http://[::1]:8080/x"), Some("::1".into()));
        assert_eq!(host_from_address_bar("Search or type URL"), None);
        assert_eq!(host_from_address_bar("github"), None);
        assert_eq!(host_from_address_bar("chrome://settings"), None);
        assert_eq!(host_from_address_bar("about:blank"), None);
        assert_eq!(host_from_address_bar(""), None);
    }

    #[test]
    fn host_match_score_is_strict_and_ignores_title_weak_words() {
        let gh = scored("GitHub", "https://github.com");
        assert_eq!(gh.host_match_score("github.com"), 3);
        assert_eq!(gh.host_match_score("gist.github.com"), 2);
        assert_eq!(gh.host_match_score("github.com.evil.example"), 0);
        // 浏览器严格判定：空 host / 标题相同词 / 自定义弱词都不能救。
        assert_eq!(gh.host_match_score(""), 0);
        assert_eq!(gh.host_match_score("gitlab.com"), 0);
        let named = scored("Sign in", "https://github.com");
        assert_eq!(named.host_match_score("login.example.com"), 0);
        // 同站子域：条目 login.github.com 在 github.com 上为 2 分。
        let login = scored("GitHub Login", "https://login.github.com");
        assert_eq!(login.host_match_score("github.com"), 2);
    }

    #[test]
    fn split_match_words_splits_and_drops_noise() {
        assert_eq!(
            split_match_words("mockplus 阿里云,RAM，  a  "),
            vec!["mockplus", "阿里云", "ram"]
        );
        assert!(split_match_words("  , ， ").is_empty());
        // 单字无信号（误伤面太大），切分时直接丢掉。
        assert!(split_match_words("a").is_empty());
    }

    #[test]
    fn match_score_with_custom_words() {
        // 中文名 vs 英文标题：默认 0 分，补词后直达 3 分。
        let it = scored("阿里云", "https://account.aliyun.com/login");
        assert_eq!(it.match_score("msedge", "RAM 登录"), 0);
        let words = split_match_words("aliyun RAM");
        assert_eq!(it.match_score_with("msedge", "RAM 登录", &words), 3);
        // 命中条目名/用户名/URI 维度同样强匹配。
        let mut gh = scored("github", "https://github.com");
        gh.username = "dev01@example.com".into();
        assert_eq!(
            gh.match_score_with("chrome", "无关标题", &split_match_words("github")),
            3
        );
        assert_eq!(
            gh.match_score_with("chrome", "无关标题", &split_match_words("example")),
            3
        );
        // 空上下文不加分（防全库误弹）。
        assert_eq!(it.match_score_with("", "", &words), 0);
        // 无额外词退化为默认口径。
        assert_eq!(
            it.match_score_with("msedge", "RAM 登录", &[]),
            it.match_score("msedge", "RAM 登录")
        );
    }
}
