//! 拼音字母表（全仓唯一实现）。
//!
//! 为什么单独成 crate：这段逻辑被三处需要，而三者依赖差异很大——
//!   1. `findx2-content`：内容索引的拼音辅库（带 tantivy，重）
//!   2. `findx2-content::snippet`：摘要/文档内的命中定位（同上）
//!   3. `findx2-gui-native`：文档预览高亮（**不能**依赖 tantivy，否则前端拖进整个索引引擎）
//! 之前 GUI 自己复制了一份 `pinyin::ToPinyin` + `plain()` 调用，于是同一份字母表
//! 出现了第三个副本，各自漂移：`plain()` 对 ü 返回 "lü"，而用户输入与索引都用 "lv"，
//! 结果「绿/女/吕/律/旅/略」全族的拼音能搜到、预览里却不高亮（马/春/田 却正常）。
//! 现在所有换算只经这里，由 `plain_ascii` 一处保证 ASCII 口径。

use pinyin::ToPinyin;

/// 每多少个音节一块（写辅库时块内首字母直连，控制 token 长度）。
pub const CHUNK_SYLLABLES: usize = 20;

/// 全拼文本的最大字符数（防病态长文档把辅库写爆）。
pub const MAX_FULL_CHARS: usize = 500_000;

/// 文本 → (initials 全文, 全拼全文)：增量路径共用（与回填同一算法）。
pub fn pinyin_texts(text: &str) -> (String, String) {
    let chars: Vec<char> = text.chars().filter(|c| is_cjk(*c)).collect();
    if chars.is_empty() {
        return (String::new(), String::new());
    }
    (initials_text(&chars), full_text(&chars))
}

/// 把 `pinyin` crate 的 `plain()` 归一化成**纯 ASCII** 拼音（见下方 plain_ascii）。
/// 把 `pinyin` crate 的 `plain()` 归一化成**纯 ASCII** 拼音。
///
/// 这是全仓库**唯一**的拼音字母表出口：索引（`full_text`）和查询侧对齐
/// （`pinyin_spans` 命中定位、摘要 `<b>` 高亮）都经过这里，保证两侧永不漂移。
///
/// 为什么必须归一化：用户键盘打不出 ü，输入 `lvzheng`，`split_pinyin_query`
/// 也只能切出纯 ASCII 的 ["lv","zheng"]。若这里返回 "lü"，则
/// 索引存 `lü`、查询找 `lv`，绿/女/吕/律/率/旅/铝/略 全族拼音永远 0 命中；
/// 更隐蔽的是 `pinyin_spans` 同样拿不到命中区间 → 文档预览里也不会有高亮。
/// `plain()` 里带 ü 的音节只有 lü/lüe/nü/nüe 四个（j/q/x/y 后写作 u）。
pub fn plain_ascii(plain: &'static str) -> &'static str {
    match plain {
        "lü" => "lv",
        "lüe" => "lve",
        "nü" => "nv",
        "nüe" => "nve",
        other => other,
    }
}

/// 单个 CJK 字符 → (全拼, 首字母)；非 CJK 返回 None。
pub fn pinyin_of(ch: char) -> Option<(&'static str, char)> {
    let s = ch.to_string();
    let mut it = s.as_str().to_pinyin();
    match it.next() {
        Some(Some(p)) => p.first_letter().chars().next().map(|c| (plain_ascii(p.plain()), c)),
        _ => None,
    }
}

pub fn is_cjk(c: char) -> bool {
    // CJK 统一表意 + 扩展 A~G + 兼容区 + 日文假名/谚文（顺带覆盖）。
    matches!(c,
        '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' |
        '\u{20000}'..='\u{2EBEF}' | '\u{30000}'..='\u{3134F}' |
        '\u{F900}'..='\u{FAFF}' | '\u{3040}'..='\u{30FF}' |
        '\u{AC00}'..='\u{D7AF}')
}

/// CJK 字序 → initials 文本（每 CHUNK_SYLLABLES 个音节一块，块内首字母直连）。
pub fn initials_text(chars: &[char]) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in chars {
        let Some((_, first)) = pinyin_of(*ch) else {
            continue;
        };
        if count > 0 && count % CHUNK_SYLLABLES == 0 {
            out.push(' ');
        }
        out.push(first);
        count += 1;
    }
    out
}

/// CJK 字序 → 全拼文本（空格分隔；超限截断）。
pub fn full_text(chars: &[char]) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in chars {
        if count >= MAX_FULL_CHARS {
            break;
        }
        let Some((plain, _)) = pinyin_of(*ch) else {
            continue;
        };
        if !out.is_empty() {
            out.push(' ');
        }
        // ü 必须归一化成 ASCII 的 v：用户键盘打不出 ü，查询侧 `split_pinyin_query`
        // 把 "lvzheng" 切成 ["lv","zheng"]。若索引里存 "lü zheng"，
        // 带 ü 的字（绿/女/吕/律/率/旅/铝…）永远不可能被拼音命中。
        // 实测 `pinyin_texts("绿证")` 曾返回 "lü zheng"，与查询的 "lv" 不匹配 —— 
        // 这就是「全拼搜 lvzheng 搜不到绿证」的直接原因。
        for c in plain.chars() {
            out.push(match c {
                'ü' | 'ǖ' | 'ǘ' | 'ǚ' | 'ǜ' => 'v',
                'Ü' | 'Ǖ' | 'Ǘ' | 'Ǚ' | 'Ǜ' => 'V',
                _ => c,
            });
        }
        count += 1;
    }
    out
}

/// 标准模糊音变体（前后鼻音 + 平翘舌；不含输入本身，调用方自行 prepend）。
/// 查询扩展用：索引里只会出现真实音节，过度生成无害（匹配不到即无命中）。
/// 初衷：`shousuo` 命中"搜索"（sou/shou），`zang` 命中"张"（zhang/zh 前缀对）。
pub fn fuzzy_variants(syl: &str) -> Vec<&'static str> {
    // 注：返回 'static 需查表而非拼接；表覆盖常用音节，漏收即无扩展（行为退化为精确）。
    const PAIRS: &[(&str, &str)] = &[
        ("zhang", "zang"),
        ("zhan", "zan"),
        ("zhao", "zao"),
        ("zha", "za"),
        ("zhei", "zei"),
        ("zhen", "zen"),
        ("zheng", "zeng"),
        ("zhi", "zi"),
        ("zhong", "zong"),
        ("zhou", "zou"),
        ("zhu", "zu"),
        ("zhua", "zua"),
        ("zhuai", "zuai"),
        ("zhuan", "zuan"),
        ("zhuang", "zuang"),
        ("zhui", "zui"),
        ("zhun", "zun"),
        ("zhuo", "zuo"),
        ("chang", "cang"),
        ("chan", "can"),
        ("chao", "cao"),
        ("cha", "ca"),
        ("che", "ce"),
        ("chen", "cen"),
        ("cheng", "ceng"),
        ("chi", "ci"),
        ("chong", "cong"),
        ("chou", "cou"),
        ("chu", "cu"),
        ("chuan", "cuan"),
        ("chuang", "cuang"),
        ("chui", "cui"),
        ("chun", "cun"),
        ("chuo", "cuo"),
        ("shang", "sang"),
        ("shan", "san"),
        ("shao", "sao"),
        ("sha", "sa"),
        ("she", "se"),
        ("shen", "sen"),
        ("sheng", "seng"),
        ("shi", "si"),
        ("shou", "sou"),
        ("shu", "su"),
        ("shua", "sua"),
        ("shuai", "suai"),
        ("shuan", "suan"),
        ("shuang", "suang"),
        ("shui", "sui"),
        ("shun", "sun"),
        ("shuo", "suo"),
        ("lin", "ling"),
        ("min", "ming"),
        ("nin", "ning"),
        ("bin", "bing"),
        ("pin", "ping"),
        ("jin", "jing"),
        ("qin", "qing"),
        ("xin", "xing"),
        ("yin", "ying"),
        ("men", "meng"),
        ("fen", "feng"),
        ("gen", "geng"),
        ("ken", "keng"),
        ("hen", "heng"),
        ("ren", "reng"),
        ("zen", "zeng"),
        ("cen", "ceng"),
        ("sen", "seng"),
        ("man", "mang"),
        ("nan", "nang"),
        ("lan", "lang"),
        ("gan", "gang"),
        ("kan", "kang"),
        ("han", "hang"),
        ("ran", "rang"),
        ("zan", "zang"),
        ("can", "cang"),
        ("san", "sang"),
    ];
    let mut out = vec![];
    // 精确音节本身是否在表里不重要；调用方保证输入是切分出的真实音节。
    for (a, b) in PAIRS {
        if *a == syl {
            out.push(*b);
            break;
        }
        if *b == syl {
            out.push(*a);
            break;
        }
    }
    out
}

/// 标准无调拼音节集合（含 `lv`/`nv`/`lue`/`nue` 写法；`ü` 按 `v` 归一）。
///
/// 覆盖 GB/T 16159 常用音节 + 口语残留（`dei`/`den`/`kei`/`lo` 等），贪心最长
/// 匹配够用；漏收的生僻拼写走“已切分头 + 尾部前缀”降级，不会零命中。
pub fn is_pinyin_syllable(s: &str) -> bool {
    matches!(s,
        "a" | "ai" | "an" | "ang" | "ao" | "ba" | "bai" | "ban" | "bang" | "bao"
        | "bei" | "ben" | "beng" | "bi" | "bian" | "biao" | "bie" | "bin" | "bing"
        | "bo" | "bu" | "ca" | "cai" | "can" | "cang" | "cao" | "ce" | "cen" | "ceng"
        | "cha" | "chai" | "chan" | "chang" | "chao" | "che" | "chen" | "cheng"
        | "chi" | "chong" | "chou" | "chu" | "chuai" | "chuan" | "chuang" | "chui"
        | "chun" | "chuo" | "ci" | "cong" | "cou" | "cu" | "cuan" | "cui" | "cun"
        | "cuo" | "da" | "dai" | "dan" | "dang" | "dao" | "de" | "dei" | "den"
        | "deng" | "di" | "dian" | "diao" | "die" | "ding" | "diu" | "dong" | "dou"
        | "du" | "duan" | "dui" | "dun" | "duo" | "e" | "ei" | "en" | "eng" | "er"
        | "fa" | "fan" | "fang" | "fei" | "fen" | "feng" | "fo" | "fou" | "fu"
        | "ga" | "gai" | "gan" | "gang" | "gao" | "ge" | "gei" | "gen" | "geng"
        | "gong" | "gou" | "gu" | "gua" | "guai" | "guan" | "guang" | "gui" | "gun"
        | "guo" | "ha" | "hai" | "han" | "hang" | "hao" | "he" | "hei" | "hen"
        | "heng" | "hong" | "hou" | "hu" | "hua" | "huai" | "huan" | "huang" | "hui"
        | "hun" | "huo" | "ji" | "jia" | "jian" | "jiang" | "jiao" | "jie" | "jin"
        | "jing" | "jiong" | "jiu" | "ju" | "juan" | "jue" | "jun" | "ka" | "kai"
        | "kan" | "kang" | "kao" | "ke" | "kei" | "ken" | "keng" | "kong" | "kou"
        | "ku" | "kua" | "kuai" | "kuan" | "kuang" | "kui" | "kun" | "kuo" | "la"
        | "lai" | "lan" | "lang" | "lao" | "le" | "lei" | "leng" | "li" | "lia"
        | "lian" | "liang" | "liao" | "lie" | "lin" | "ling" | "liu" | "long"
        | "lou" | "lu" | "luan" | "lun" | "luo" | "lue" | "lv" | "ma" | "mai"
        | "man" | "mang" | "mao" | "me" | "mei" | "men" | "meng" | "mi" | "mian"
        | "miao" | "mie" | "min" | "ming" | "miu" | "mo" | "mou" | "mu" | "na"
        | "nai" | "nan" | "nang" | "nao" | "ne" | "nei" | "nen" | "neng" | "ni"
        | "nian" | "niang" | "niao" | "nie" | "nin" | "ning" | "niu" | "nong"
        | "nou" | "nu" | "nuan" | "nun" | "nuo" | "nue" | "nv" | "o" | "ou" | "pa"
        | "pai" | "pan" | "pang" | "pao" | "pei" | "pen" | "peng" | "pi" | "pian"
        | "piao" | "pie" | "pin" | "ping" | "po" | "pou" | "pu" | "qi" | "qia"
        | "qian" | "qiang" | "qiao" | "qie" | "qin" | "qing" | "qiong" | "qiu"
        | "qu" | "quan" | "que" | "qun" | "ran" | "rang" | "rao" | "re" | "ren"
        | "reng" | "ri" | "rong" | "rou" | "ru" | "ruan" | "rui" | "run" | "ruo"
        | "sa" | "sai" | "san" | "sang" | "sao" | "se" | "sen" | "seng" | "sha"
        | "shai" | "shan" | "shang" | "shao" | "she" | "shei" | "shen" | "sheng"
        | "shi" | "shou" | "shu" | "shua" | "shuai" | "shuan" | "shuang" | "shui"
        | "shun" | "shuo" | "si" | "song" | "sou" | "su" | "suan" | "sui" | "sun"
        | "suo" | "ta" | "tai" | "tan" | "tang" | "tao" | "te" | "tei" | "teng"
        | "ti" | "tian" | "tiao" | "tie" | "ting" | "tong" | "tou" | "tu" | "tuan"
        | "tui" | "tun" | "tuo" | "wa" | "wai" | "wan" | "wang" | "wei" | "wen"
        | "weng" | "wo" | "wu" | "xi" | "xia" | "xian" | "xiang" | "xiao" | "xie"
        | "xin" | "xing" | "xiong" | "xiu" | "xu" | "xuan" | "xue" | "xun" | "ya"
        | "yan" | "yang" | "yao" | "ye" | "yi" | "yin" | "ying" | "yo" | "yong"
        | "you" | "yu" | "yuan" | "yue" | "yun" | "za" | "zai" | "zan" | "zang"
        | "zao" | "ze" | "zei" | "zen" | "zeng" | "zha" | "zhai" | "zhan" | "zhang"
        | "zhao" | "zhe" | "zhei" | "zhen" | "zheng" | "zhi" | "zhong" | "zhou"
        | "zhu" | "zhua" | "zhuai" | "zhuan" | "zhuang" | "zhui" | "zhun" | "zhuo"
        | "zi" | "zong" | "zou" | "zu" | "zuan" | "zui" | "zun" | "zuo")
}

/// 连写全拼切音节（如 `quanwen` → 头 `["quan"]` + 尾 `"wen"` 全切；`quanwe` →
/// 头 `["quan"]` + 尾 `"we"` 待补全；`qw` → `None` 走首字母正则）。
///
/// 只接受纯小写字母（调用方保证已小写、无空格）；含其他字符直接 `None`。
/// 返回 `(已切完整音节, 剩余尾巴)`；完整切分时尾巴为空串。
/// 全切失败且一个完整音节都拿不到时返回 `None`（首字母/垃圾输入走原正则路）。
pub fn split_pinyin_query(q: &str) -> Option<(Vec<String>, String)> {
    if q.is_empty() || !q.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let mut heads: Vec<String> = Vec::new();
    let mut pos = 0usize;
    let bytes = q.as_bytes();
    while pos < q.len() {
        let mut matched: Option<&str> = None;
        let max_len = (q.len() - pos).min(6);
        for len in (1..=max_len).rev() {
            let cand = &q[pos..pos + len];
            if is_pinyin_syllable(cand) {
                matched = Some(cand);
                break;
            }
        }
        match matched {
            Some(syl) => {
                heads.push(syl.to_string());
                pos += syl.len();
            }
            None => {
                // 剩下的全是尾巴（用户正在输入的半个音节）。
                let tail = q[pos..].to_string();
                // 尾巴必须是纯字母（已保证）且不能太长（防 `qw` 类首字母串被误切）。
                if heads.is_empty() {
                    return None;
                }
                let _ = bytes;
                return Some((heads, tail));
            }
        }
    }
    if heads.len() < 2 && heads.first().map(|h| h == q).unwrap_or(false) {
        // 单音节原样（如 `ma`）：与原单 token 路等价，交回调用方走原路。
        return None;
    }
    Some((heads, String::new()))
}
#[cfg(test)]
mod ascii_contract_tests {
    use super::*;

    /// 唯一字母表的契约：带 ü 的音节必须归一化成 ASCII 的 v。
    /// 这是索引、命中定位、GUI 预览三处共用的唯一口径，任何改动都等于全仓行为变更。
    #[test]
    fn umlaut_syllables_are_ascii() {
        for (ch, want) in [('绿', "lv"), ('女', "nv"), ('略', "lve"), ('虐', "nve"), ('旅', "lv")] {
            let (plain, _) = pinyin_of(ch).expect("CJK");
            assert_eq!(plain, want, "{ch} 的拼音应为 {want}");
            assert!(plain.is_ascii(), "{ch} → {plain:?} 含非 ASCII");
        }
        for (ch, want) in [('马', "ma"), ('春', "chun"), ('田', "tian")] {
            assert_eq!(pinyin_of(ch).expect("CJK").0, want);
        }
    }

    /// 索引写入的 token 必须与查询切分结果一致（两侧永不漂移）。
    #[test]
    fn index_tokens_match_query_syllables() {
        let (_, full) = pinyin_texts("绿证");
        assert_eq!(full, "lv zheng");
        let (heads, tail) = split_pinyin_query("lvzheng").expect("可切分");
        assert_eq!(heads, full.split(' ').collect::<Vec<_>>());
        assert!(tail.is_empty());
    }

    /// 首字母不受 ü 影响。
    #[test]
    fn initials_ignore_umlaut() {
        assert_eq!(pinyin_texts("绿证").0, "lz");
        assert_eq!(pinyin_texts("女装").0, "nz");
    }
}