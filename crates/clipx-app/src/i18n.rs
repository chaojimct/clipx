//! 国际化（i18n）：简体中文 / 繁體中文 / English 三语。
//!
//! 设计取舍：
//! - 源码里的中文原文就是词典键（`t("剪贴板")`），简体中文直接原样返回，不查表；
//!   英文查 `EN` 静态表，缺条目回退中文（渐进覆盖，绝不 panic）；
//!   繁體中文用词表 + 字表转换（`to_tw`），静态字符串结果缓存并 `leak` 成 `&'static str`
//!   （键集合有限，泄漏量有界）。
//! - 单测环境（`cfg(test)`）里未显式 `set_lang` 时 `current()` 恒为 `ZhCn`：
//!   老单测断言的是一堆中文文案，不能因为 CI runner 是 en-US 就挂。
//!   需要测多语言的用例用 `tr(lang, s)` 纯函数或显式 `set_lang` 并复位。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    ZhCn,
    ZhTw,
    En,
}

const UNSET: u8 = 0xFF;
static CUR: AtomicU8 = AtomicU8::new(UNSET);

/// 设置页「界面语言」下拉的候选（原始值, 展示文案）。`system` = 跟随系统。
pub const LANG_OPTIONS: &[(&str, &str)] = &[
    ("system", "跟随系统"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("en-US", "English"),
];

/// 设置值 → 生效语言（`system` / 未知值走系统语言）。
pub fn resolve(setting: &str) -> Lang {
    match setting {
        "zh-CN" => Lang::ZhCn,
        "zh-TW" => Lang::ZhTw,
        "en-US" => Lang::En,
        _ => system_lang(),
    }
}

/// Windows LANGID → 三语（主语言 0x04 = 中文；台湾/香港/澳门子语言 → 繁中）。
pub fn lang_from_win_id(id: u16) -> Lang {
    let primary = id & 0x03FF;
    let sub = (id >> 10) & 0x3F;
    if primary == 0x04 {
        if matches!(sub, 0x01 | 0x03 | 0x05) {
            Lang::ZhTw
        } else {
            Lang::ZhCn
        }
    } else {
        Lang::En
    }
}

#[cfg(windows)]
fn system_lang() -> Lang {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    lang_from_win_id(unsafe { GetUserDefaultUILanguage() })
}

/// BCP-47 / POSIX 语言标签 → 三语（`zh-Hans-CN`、`zh-Hant-TW`、`zh_HK`、`en-US`）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn lang_from_tag(tag: &str) -> Lang {
    let l = tag.trim().to_ascii_lowercase().replace('_', "-");
    let mut parts = l.split('-');
    if parts.next() != Some("zh") {
        return Lang::En;
    }
    let rest: Vec<&str> = parts.collect();
    if rest.contains(&"hans") {
        Lang::ZhCn
    } else if rest.iter().any(|p| matches!(*p, "hant" | "tw" | "hk" | "mo")) {
        Lang::ZhTw
    } else {
        Lang::ZhCn
    }
}

/// macOS：读系统首选语言（`CFLocaleCopyPreferredLanguages`）。
/// 从 Finder / 登录项启动的 GUI 应用没有 `LANG` 环境变量，只能走系统接口。
#[cfg(target_os = "macos")]
fn system_lang() -> Lang {
    static CACHED: OnceLock<Lang> = OnceLock::new();
    *CACHED.get_or_init(|| {
        crate::mac_ax::preferred_language()
            .map(|tag| lang_from_tag(&tag))
            .unwrap_or(Lang::ZhCn)
    })
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn system_lang() -> Lang {
    // 非 Windows：环境变量兜底（macOS 的 AppleLanguages 需要 plist 读取，这里用 LANG 足够）。
    for k in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(v) = std::env::var(k) {
            if v.is_empty() {
                continue;
            }
            let l = v.to_ascii_lowercase();
            if l.starts_with("zh_tw") || l.starts_with("zh_hk") || l.contains("hant") {
                return Lang::ZhTw;
            }
            if l.starts_with("zh") {
                return Lang::ZhCn;
            }
            return Lang::En;
        }
    }
    Lang::ZhCn
}

/// 当前生效语言。未设置时：单测 → 简中；发布版 → 跟随系统。
pub fn current() -> Lang {
    let v = CUR.load(Ordering::Relaxed);
    if v == UNSET {
        if cfg!(test) {
            return Lang::ZhCn;
        }
        return resolve("system");
    }
    match v {
        1 => Lang::ZhTw,
        2 => Lang::En,
        _ => Lang::ZhCn,
    }
}

pub fn set_lang(l: Lang) {
    CUR.store(l as u8, Ordering::Relaxed);
}

/// 按设置值（`language` 字段）切换生效语言。
pub fn set_from_setting(setting: &str) {
    set_lang(resolve(setting));
}

/// 翻译静态文案：`t("剪贴板")`。
pub fn t(zh: &'static str) -> &'static str {
    tr(current(), zh)
}

/// 翻译动态/拼接文案（模板、`format!` 出来的串、状态行）。
/// 整串在词典里就整串翻译；否则繁中做字词转换，英文原样回退。
pub fn tf(zh: &str) -> String {
    if let Some((mz, me)) = mac_text(zh) {
        return match current() {
            Lang::ZhCn => mz.to_string(),
            Lang::En => me.to_string(),
            Lang::ZhTw => to_tw(mz),
        };
    }
    match current() {
        Lang::ZhCn => zh.to_string(),
        Lang::En => en_map()
            .get(zh)
            .map(|s| (*s).to_string())
            .unwrap_or_else(|| zh.to_string()),
        Lang::ZhTw => to_tw(zh),
    }
}

/// 模板词条填充：`f1("共 {} 条", n)`。词典用 `{}` 占位，按出现顺序逐个替换。
pub fn f1(zh: &str, a: impl std::fmt::Display) -> String {
    tf(zh).replacen("{}", &a.to_string(), 1)
}

/// 两个占位符的模板词条填充：`f2("第 {} / {} 页", a, b)`。
pub fn f2(zh: &str, a: impl std::fmt::Display, b: impl std::fmt::Display) -> String {
    tf(zh)
        .replacen("{}", &a.to_string(), 1)
        .replacen("{}", &b.to_string(), 1)
}

/// 三个占位符的模板词条填充：`f3("共 {} 项（当前路径 {} · 全盘 {}）", a, b, c)`。
pub fn f3(zh: &str, a: impl std::fmt::Display, b: impl std::fmt::Display, c: impl std::fmt::Display) -> String {
    tf(zh)
        .replacen("{}", &a.to_string(), 1)
        .replacen("{}", &b.to_string(), 1)
        .replacen("{}", &c.to_string(), 1)
}

/// 具名占位符填充：`fill("下载失败：{reason}，请稍后重试", &[("{reason}", &reason)])`。
/// 先按当前语言翻译模板，再逐个替换 `{name}` 占位符。
pub fn fill(zh: &str, pairs: &[(&str, &str)]) -> String {
    let mut s = tf(zh);
    for (k, v) in pairs {
        s = s.replace(k, v);
    }
    s
}

/// 显式指定语言的静态翻译（单测 / 与当前语言无关的场合）。
pub fn tr(lang: Lang, zh: &'static str) -> &'static str {
    if let Some((mz, me)) = mac_text(zh) {
        return match lang {
            Lang::ZhCn => mz,
            Lang::En => me,
            Lang::ZhTw => tw_static(mz),
        };
    }
    match lang {
        Lang::ZhCn => zh,
        Lang::En => en_map().get(zh).copied().unwrap_or(zh),
        Lang::ZhTw => tw_static(zh),
    }
}

/// macOS 平台文案覆盖；其他平台与单测恒为 None。
fn mac_text(zh: &str) -> Option<(&'static str, &'static str)> {
    if !cfg!(all(target_os = "macos", not(test))) {
        return None;
    }
    static MAP: OnceLock<HashMap<&'static str, (&'static str, &'static str)>> = OnceLock::new();
    MAP.get_or_init(|| MAC_TEXT.iter().map(|(k, z, e)| (*k, (*z, *e))).collect())
        .get(zh)
        .copied()
}

fn en_map() -> &'static HashMap<&'static str, &'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::with_capacity(EN.len() + EN_ONBOARDING.len() + EN_POPUP.len());
        for (k, v) in EN.iter().chain(EN_ONBOARDING).chain(EN_POPUP) {
            m.insert(*k, *v);
        }
        m
    })
}

fn tw_cache() -> &'static Mutex<HashMap<&'static str, &'static str>> {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, &'static str>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn tw_static(zh: &'static str) -> &'static str {
    {
        if let Ok(g) = tw_cache().lock() {
            if let Some(v) = g.get(zh) {
                return v;
            }
        }
    }
    let conv = to_tw(zh);
    if conv == zh {
        return zh;
    }
    let leaked: &'static str = Box::leak(conv.into_boxed_str());
    if let Ok(mut g) = tw_cache().lock() {
        g.insert(zh, leaked);
    }
    leaked
}

/// 简体 → 繁體（词表优先、字表兜底；未知字符原样保留）。
pub fn to_tw(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut rest = s;
    'outer: while !rest.is_empty() {
        for (from, to) in TW_WORDS {
            if rest.starts_with(from) {
                out.push_str(to);
                rest = &rest[from.len()..];
                continue 'outer;
            }
        }
        let c = rest.chars().next().unwrap();
        out.push(tw_char(c));
        rest = &rest[c.len_utf8()..];
    }
    out
}

fn tw_char(c: char) -> char {
    static MAP: OnceLock<HashMap<char, char>> = OnceLock::new();
    let m = MAP.get_or_init(|| TW_CHARS.iter().copied().collect());
    m.get(&c).copied().unwrap_or(c)
}

/// 繁中词表（最长优先，必须按长度降序手工维护）。
const TW_WORDS: &[(&str, &str)] = &[
    ("资源管理器", "檔案總管"),
    ("资源管理器内", "檔案總管內"),
    ("剪贴板", "剪貼簿"),
    ("快捷键", "快速鍵"),
    ("菜单栏", "選單列"),
    ("拓展包", "擴充包"),
    ("对话框", "對話框"),
    ("文件夹", "資料夾"),
    ("悬浮球", "懸浮球"),
    ("密码库", "密碼庫"),
    ("密码", "密碼"),
    ("设置", "設定"),
    ("默认", "預設"),
    ("鼠标", "滑鼠"),
    ("窗口", "視窗"),
    ("文件", "檔案"),
    ("数据", "資料"),
    ("信息", "資訊"),
    ("软件", "軟體"),
    ("程序", "程式"),
    ("进程", "處理程序"),
    ("后台", "背景"),
    ("运行", "執行"),
    ("支持", "支援"),
    ("视频", "影片"),
    ("网络", "網路"),
    ("登录", "登入"),
    ("账户", "帳戶"),
    ("账号", "帳號"),
    ("队列", "佇列"),
    ("悬浮", "懸浮"),
    ("合并", "合併"),
    ("历史", "歷史"),
    ("记录", "記錄"),
    ("预览", "預覽"),
    ("列表", "清單"),
    ("选项", "選項"),
    ("检查", "檢查"),
    ("下载", "下載"),
    ("上传", "上傳"),
    ("粘贴", "貼上"),
    ("托盘", "系統匣"),
    ("图标", "圖示"),
    ("启动", "啟動"),
    ("开机", "開機"),
    ("解锁", "解鎖"),
    ("锁定", "鎖定"),
    ("注册", "註冊"),
    ("保存", "儲存"),
    ("存储", "儲存"),
    ("输入", "輸入"),
    ("输出", "輸出"),
    ("检索", "檢索"),
    ("搜索", "搜尋"),
    ("查找", "尋找"),
    ("过滤", "篩選"),
    ("筛选", "篩選"),
    ("菜单", "選單"),
    ("插件", "外掛"),
    ("图片", "圖片"),
    ("截图", "截圖"),
    ("空格", "空白鍵"),
    ("按键", "按鍵"),
    ("修饰键", "修飾鍵"),
    ("冲突", "衝突"),
    ("错误", "錯誤"),
    ("失败", "失敗"),
    ("线程", "執行緒"),
    ("状态", "狀態"),
    ("进度", "進度"),
    ("复制", "複製"),
    ("选中", "選取"),
    ("选择", "選擇"),
    ("点击", "點擊"),
    ("双击", "連按兩下"),
    ("单击", "按一下"),
    ("显示", "顯示"),
    ("隐藏", "隱藏"),
    ("开启", "開啟"),
    ("关闭", "關閉"),
    ("启用", "啟用"),
    ("应用", "應用"),
    ("当前", "目前"),
    ("自动", "自動"),
    ("手动", "手動"),
    ("模拟", "模擬"),
    ("高级", "進階"),
    ("常规", "一般"),
    ("关于", "關於"),
    ("构建", "建置"),
    ("目录", "目錄"),
    ("路径", "路徑"),
    ("导入", "匯入"),
    ("导出", "匯出"),
    ("服务器", "伺服器"),
    ("验证码", "驗證碼"),
    ("邮箱", "信箱"),
    ("设置", "設定"),
    ("后台", "背景"),
];

/// 简 → 繁 字表（按 `char` 升序排列，供二分查找）。
const TW_CHARS: &[(char, char)] = &[
    ('万', '萬'), ('与', '與'), ('专', '專'), ('业', '業'), ('东', '東'), ('丝', '絲'), ('两', '兩'),
    ('严', '嚴'), ('丧', '喪'), ('个', '個'), ('丰', '豐'), ('临', '臨'), ('为', '為'), ('丽', '麗'),
    ('举', '舉'), ('义', '義'), ('乌', '烏'), ('乐', '樂'), ('乔', '喬'), ('习', '習'), ('乡', '鄉'),
    ('书', '書'), ('买', '買'), ('乱', '亂'), ('争', '爭'), ('于', '於'), ('亏', '虧'), ('云', '雲'),
    ('亚', '亞'), ('产', '產'), ('亩', '畝'), ('亲', '親'), ('亿', '億'), ('仅', '僅'), ('从', '從'),
    ('仑', '侖'), ('仓', '倉'), ('仪', '儀'), ('们', '們'), ('价', '價'), ('众', '眾'), ('优', '優'),
    ('伙', '夥'), ('会', '會'), ('传', '傳'), ('伤', '傷'), ('伦', '倫'), ('伪', '偽'), ('体', '體'),
    ('余', '餘'), ('佣', '傭'), ('侠', '俠'), ('侧', '側'), ('侨', '僑'), ('侩', '儈'), ('俭', '儉'),
    ('债', '債'), ('倾', '傾'), ('偿', '償'), ('储', '儲'), ('儿', '兒'), ('兑', '兌'), ('党', '黨'),
    ('兰', '蘭'), ('关', '關'), ('兴', '興'), ('养', '養'), ('兽', '獸'), ('内', '內'), ('冈', '岡'),
    ('册', '冊'), ('写', '寫'), ('军', '軍'), ('农', '農'), ('冯', '馮'), ('冲', '衝'), ('决', '決'),
    ('况', '況'), ('冻', '凍'), ('净', '淨'), ('凉', '涼'), ('减', '減'), ('凑', '湊'), ('准', '準'),
    ('几', '幾'), ('凤', '鳳'), ('凭', '憑'), ('击', '擊'), ('凿', '鑿'), ('划', '劃'), ('刘', '劉'),
    ('则', '則'), ('刚', '剛'), ('创', '創'), ('删', '刪'), ('别', '別'), ('刮', '颳'), ('制', '製'),
    ('剂', '劑'), ('剑', '劍'), ('剧', '劇'), ('劝', '勸'), ('办', '辦'), ('务', '務'), ('动', '動'),
    ('励', '勵'), ('劲', '勁'), ('劳', '勞'), ('势', '勢'), ('勋', '勳'), ('勾', '勾'), ('区', '區'),
    ('医', '醫'), ('华', '華'), ('协', '協'), ('单', '單'), ('卖', '賣'), ('卢', '盧'), ('卫', '衛'),
    ('却', '卻'), ('厂', '廠'), ('厅', '廳'), ('历', '歷'), ('厉', '厲'), ('压', '壓'), ('厌', '厭'),
    ('厕', '廁'), ('厘', '釐'), ('县', '縣'), ('参', '參'), ('双', '雙'), ('发', '發'), ('变', '變'),
    ('叙', '敘'), ('叠', '疊'), ('只', '只'), ('台', '台'), ('叶', '葉'), ('号', '號'), ('叹', '嘆'),
    ('吗', '嗎'), ('吨', '噸'), ('听', '聽'), ('启', '啟'), ('吴', '吳'), ('呐', '吶'), ('员', '員'),
    ('呛', '嗆'), ('呜', '嗚'), ('咏', '詠'), ('响', '響'), ('哑', '啞'), ('哗', '嘩'), ('唤', '喚'),
    ('啧', '嘖'), ('喷', '噴'), ('嘱', '囑'), ('团', '團'), ('园', '園'), ('围', '圍'), ('图', '圖'),
    ('圆', '圓'), ('圣', '聖'), ('场', '場'), ('坏', '壞'), ('块', '塊'), ('坚', '堅'), ('坛', '壇'),
    ('坝', '壩'), ('坞', '塢'), ('坟', '墳'), ('坠', '墜'), ('垄', '壟'), ('垒', '壘'), ('垫', '墊'),
    ('墙', '牆'), ('增', '增'), ('墨', '墨'), ('壶', '壺'), ('处', '處'), ('备', '備'), ('复', '復'),
    ('够', '夠'), ('头', '頭'), ('夹', '夾'), ('夺', '奪'), ('奖', '獎'), ('奥', '奧'), ('妇', '婦'),
    ('妈', '媽'), ('娱', '娛'), ('婴', '嬰'), ('孙', '孫'), ('学', '學'), ('宁', '寧'), ('宝', '寶'),
    ('实', '實'), ('宠', '寵'), ('审', '審'), ('宪', '憲'), ('宫', '宮'), ('宽', '寬'), ('宾', '賓'),
    ('对', '對'), ('寻', '尋'), ('导', '導'), ('寿', '壽'), ('将', '將'), ('尔', '爾'), ('尘', '塵'),
    ('尝', '嘗'), ('层', '層'), ('属', '屬'), ('岁', '歲'), ('岂', '豈'), ('岗', '崗'), ('岛', '島'),
    ('峡', '峽'), ('币', '幣'), ('帅', '帥'), ('师', '師'), ('帐', '帳'), ('帘', '簾'), ('带', '帶'),
    ('帮', '幫'), ('干', '幹'), ('并', '並'), ('广', '廣'), ('庄', '莊'), ('庆', '慶'), ('库', '庫'),
    ('应', '應'), ('底', '底'), ('废', '廢'), ('开', '開'), ('异', '異'), ('弃', '棄'), ('张', '張'),
    ('弥', '彌'), ('弦', '弦'), ('归', '歸'), ('当', '當'), ('录', '錄'), ('彻', '徹'), ('径', '徑'),
    ('忆', '憶'), ('忧', '憂'), ('怀', '懷'), ('态', '態'), ('总', '總'), ('恋', '戀'), ('恶', '惡'),
    ('恼', '惱'), ('悬', '懸'), ('惊', '驚'), ('惧', '懼'), ('惨', '慘'), ('惯', '慣'), ('想', '想'),
    ('意', '意'), ('爱', '愛'), ('感', '感'), ('愤', '憤'), ('愿', '願'), ('戏', '戲'), ('截', '截'),
    ('户', '戶'), ('扩', '擴'), ('扫', '掃'), ('扬', '揚'), ('扰', '擾'), ('批', '批'), ('找', '找'),
    ('执', '執'), ('把', '把'), ('报', '報'), ('担', '擔'), ('拟', '擬'), ('拥', '擁'), ('择', '擇'),
    ('挂', '掛'), ('挡', '擋'), ('挤', '擠'), ('挥', '揮'), ('损', '損'), ('换', '換'), ('据', '據'),
    ('捷', '捷'), ('授', '授'), ('掉', '掉'), ('排', '排'), ('接', '接'), ('控', '控'), ('推', '推'),
    ('提', '提'), ('插', '插'), ('握', '握'), ('搜', '搜'), ('搭', '搭'), ('携', '攜'), ('摄', '攝'),
    ('摆', '擺'), ('摇', '搖'), ('数', '數'), ('整', '整'), ('断', '斷'), ('无', '無'), ('旧', '舊'),
    ('时', '時'), ('显', '顯'), ('晒', '曬'), ('晓', '曉'), ('暂', '暫'), ('术', '術'), ('机', '機'),
    ('杀', '殺'), ('杂', '雜'), ('权', '權'), ('条', '條'), ('来', '來'), ('构', '構'), ('枪', '槍'),
    ('树', '樹'), ('样', '樣'), ('档', '檔'), ('桥', '橋'), ('梦', '夢'), ('检', '檢'), ('楼', '樓'),
    ('欧', '歐'), ('欢', '歡'), ('岁', '歲'), ('残', '殘'), ('毁', '毀'), ('毕', '畢'), ('气', '氣'),
    ('汇', '匯'), ('汉', '漢'), ('没', '沒'), ('沟', '溝'), ('泪', '淚'), ('泼', '潑'), ('洁', '潔'),
    ('洒', '灑'), ('浅', '淺'), ('测', '測'), ('济', '濟'), ('浏', '瀏'), ('流', '流'), ('浪', '浪'),
    ('浮', '浮'), ('涨', '漲'), ('渐', '漸'), ('渗', '滲'), ('温', '溫'), ('湾', '灣'), ('满', '滿'),
    ('滤', '濾'), ('滥', '濫'), ('滚', '滾'), ('滞', '滯'), ('满', '滿'), ('滑', '滑'), ('演', '演'),
    ('潮', '潮'), ('激', '激'), ('灭', '滅'), ('灯', '燈'), ('灵', '靈'), ('灾', '災'), ('点', '點'),
    ('炼', '煉'), ('热', '熱'), ('焦', '焦'), ('然', '然'), ('照', '照'), ('状', '狀'), ('犹', '猶'),
    ('独', '獨'), ('猎', '獵'), ('献', '獻'), ('环', '環'), ('现', '現'), ('电', '電'), ('画', '畫'),
    ('畅', '暢'), ('疗', '療'), ('疯', '瘋'), ('症', '症'), ('监', '監'), ('盘', '盤'), ('盖', '蓋'),
    ('着', '著'), ('睁', '睜'), ('码', '碼'), ('砖', '磚'), ('础', '礎'), ('破', '破'), ('硕', '碩'),
    ('确', '確'), ('离', '離'), ('种', '種'), ('积', '積'), ('称', '稱'), ('稳', '穩'), ('穷', '窮'),
    ('窃', '竊'), ('窗', '窗'), ('竞', '競'), ('笔', '筆'), ('筑', '築'), ('筛', '篩'), ('签', '簽'),
    ('简', '簡'), ('算', '算'), ('管', '管'), ('糊', '糊'), ('类', '類'), ('粉', '粉'), ('粘', '粘'),
    ('索', '索'), ('紧', '緊'), ('纠', '糾'), ('红', '紅'), ('约', '約'), ('级', '級'), ('纪', '紀'),
    ('纯', '純'), ('纳', '納'), ('纵', '縱'), ('纷', '紛'), ('纸', '紙'), ('线', '線'), ('组', '組'),
    ('细', '細'), ('终', '終'), ('经', '經'), ('结', '結'), ('绕', '繞'), ('绘', '繪'), ('给', '給'),
    ('绝', '絕'), ('统', '統'), ('继', '繼'), ('续', '續'), ('维', '維'), ('绵', '綿'), ('综', '綜'),
    ('绿', '綠'), ('缓', '緩'), ('编', '編'), ('缩', '縮'), ('网', '網'), ('罗', '羅'), ('罚', '罰'),
    ('罢', '罷'), ('翻', '翻'), ('老', '老'), ('联', '聯'), ('声', '聲'), ('职', '職'), ('脑', '腦'),
    ('脱', '脫'), ('腾', '騰'), ('节', '節'), ('范', '範'), ('荐', '薦'), ('获', '獲'), ('营', '營'),
    ('蓝', '藍'), ('虑', '慮'), ('虽', '雖'), ('蚀', '蝕'), ('蚁', '蟻'), ('补', '補'), ('装', '裝'),
    ('视', '視'), ('览', '覽'), ('触', '觸'), ('订', '訂'), ('计', '計'), ('认', '認'), ('讨', '討'),
    ('让', '讓'), ('训', '訓'), ('议', '議'), ('记', '記'), ('设', '設'), ('许', '許'), ('论', '論'),
    ('词', '詞'), ('试', '試'), ('诗', '詩'), ('话', '話'), ('该', '該'), ('详', '詳'), ('语', '語'),
    ('误', '誤'), ('说', '說'), ('请', '請'), ('读', '讀'), ('课', '課'), ('调', '調'), ('谅', '諒'),
    ('谈', '談'), ('谋', '謀'), ('谎', '謊'), ('谐', '諧'), ('谓', '謂'), ('谢', '謝'), ('谨', '謹'),
    ('谱', '譜'), ('贝', '貝'), ('负', '負'), ('贡', '貢'), ('财', '財'), ('责', '責'), ('败', '敗'),
    ('账', '帳'), ('货', '貨'), ('质', '質'), ('贴', '貼'), ('贵', '貴'), ('贮', '貯'), ('贷', '貸'),
    ('贸', '貿'), ('费', '費'), ('贺', '賀'), ('资', '資'), ('赏', '賞'), ('赐', '賜'), ('赔', '賠'),
    ('赖', '賴'), ('赚', '賺'), ('赛', '賽'), ('赞', '讚'), ('赢', '贏'), ('赶', '趕'), ('趋', '趨'),
    ('跃', '躍'), ('践', '踐'), ('踪', '蹤'), ('车', '車'), ('轨', '軌'), ('转', '轉'), ('轮', '輪'),
    ('软', '軟'), ('轰', '轟'), ('轻', '輕'), ('载', '載'), ('较', '較'), ('辅', '輔'), ('辆', '輛'),
    ('辈', '輩'), ('辉', '輝'), ('输', '輸'), ('辞', '辭'), ('边', '邊'), ('辽', '遼'), ('达', '達'),
    ('迁', '遷'), ('过', '過'), ('迈', '邁'), ('运', '運'), ('还', '還'), ('这', '這'), ('进', '進'),
    ('远', '遠'), ('违', '違'), ('连', '連'), ('迟', '遲'), ('选', '選'), ('逊', '遜'), ('递', '遞'),
    ('逻', '邏'), ('遗', '遺'), ('避', '避'), ('邓', '鄧'), ('邮', '郵'), ('邻', '鄰'), ('郑', '鄭'),
    ('释', '釋'), ('里', '裡'), ('针', '針'), ('钉', '釘'), ('钩', '鉤'), ('钮', '鈕'), ('钱', '錢'),
    ('钳', '鉗'), ('钻', '鑽'), ('铁', '鐵'), ('铃', '鈴'), ('银', '銀'), ('锁', '鎖'), ('销', '銷'),
    ('链', '鏈'), ('错', '錯'), ('辑', '輯'), ('镜', '鏡'), ('长', '長'), ('门', '門'), ('闭', '閉'),
    ('问', '問'), ('闲', '閒'), ('间', '間'), ('闷', '悶'), ('闹', '鬧'), ('闻', '聞'), ('阀', '閥'),
    ('阁', '閣'), ('阅', '閱'), ('队', '隊'), ('阳', '陽'), ('阴', '陰'), ('阵', '陣'), ('阶', '階'),
    ('阻', '阻'), ('附', '附'), ('际', '際'), ('陆', '陸'), ('陈', '陳'), ('险', '險'), ('随', '隨'),
    ('隐', '隱'), ('隔', '隔'), ('难', '難'), ('集', '集'), ('零', '零'), ('静', '靜'), ('非', '非'),
    ('面', '面'), ('页', '頁'), ('顶', '頂'), ('项', '項'), ('顺', '順'), ('须', '須'), ('预', '預'),
    ('领', '領'), ('频', '頻'), ('题', '題'), ('颜', '顏'), ('额', '額'), ('风', '風'), ('飞', '飛'),
    ('饱', '飽'), ('饰', '飾'), ('饼', '餅'), ('养', '養'), ('余', '餘'), ('馆', '館'), ('马', '馬'),
    ('驱', '驅'), ('验', '驗'), ('驻', '駐'), ('驾', '駕'), ('骂', '罵'), ('骨', '骨'), ('高', '高'),
    ('鱼', '魚'), ('鲜', '鮮'), ('默', '默'), ('点', '點'), ('齐', '齊'), ('齿', '齒'), ('龄', '齡'),
    ('龙', '龍'), ('凭', '憑'),
];

/// 设置窗 / 托盘 / 设置项英文词典（zh → en）。键为源码里的中文原文。
/// macOS 平台文案覆盖：（原文键, mac 中文, mac 英文）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAC_TEXT: &[(&str, &str, &str)] = &[
    ("穿透 Win", "穿透 Cmd", "Pass Cmd"),
    (
        "主面板：Ctrl+` 呼出 · ↑↓ 选择 · Enter 粘贴 · Space 预览 / 检索态分词 · Del 删除 · Ctrl+P 置顶 · Tab 切换模式。托盘图标左键单击 = 显示 / 隐藏。",
        "主面板：Control+` 呼出 · ↑↓ 选择 · Enter 粘贴 · Space 预览 / 检索态分词 · fn+Delete 删除 · Cmd+P 置顶 · Tab 切换模式。菜单栏图标可显示 / 隐藏面板。",
        "Panel: Control+` opens · ↑↓ select · Enter pastes · Space previews / tokenizes · fn+Delete deletes · Cmd+P pins · Tab switches mode. Use the menu bar icon to show / hide the panel.",
    ),
    (
        "从资源管理器打开",
        "从访达打开",
        "Open in Finder",
    ),
    (
        "跟随资源管理器",
        "跟随访达",
        "Follow Finder",
    ),
    (
        "关则停新入库（托盘暂停/继续同效）",
        "关则停新入库（菜单栏暂停/继续同效）",
        "Off stops recording new items (same as menu bar Pause / Resume)",
    ),
    (
        "桌面/资源管理器无输入框时，文本图片落成时间戳文件再粘",
        "桌面/访达无输入框时，文本图片落成时间戳文件再粘",
        "When desktop/Finder has no input box, save text or images as timestamped files and paste them",
    ),
    (
        "立即生效，也决定新手引导与托盘菜单的语言",
        "立即生效，也决定新手引导与菜单栏菜单的语言",
        "Applies immediately; also used by onboarding and the menu bar menu",
    ),
    (
        "关则资源管理器内打字无反应",
        "关则访达内打字无反应",
        "Off = typing in Finder does nothing",
    ),
    (
        "资源管理器快速查找",
        "访达快速查找",
        "Finder quick find",
    ),
    (
        "资源管理器内键入即搜（Everything / FindX）。",
        "访达内键入即搜（Spotlight）。",
        "Type in Finder to search instantly (Spotlight).",
    ),
    (
        "逗号或空格分隔，命中进程名时不弹出（如 WeChat, code）",
        "逗号分隔，命中应用名时不弹出（如 WeChat, Google Chrome）",
        "Comma separated; never pop up in matching app names (e.g. WeChat, Google Chrome)",
    ),
    (
        "排查：Data/inline_focus.log 记录守卫原因/锚点耗时/接受结果（需 CLIPX_DEBUG=1，不含键入原文）。",
        "排查：数据目录下的 inline_focus.log  记录守卫原因/锚点耗时/接受结果（需 CLIPX_DEBUG=1，不含键入原文）。",
        "Troubleshooting: inline_focus.log in the data folder records guard reasons / anchor latency / accept results (requires CLIPX_DEBUG=1; typed text is never logged).",
    ),
    (
        "穿透 Ctrl",
        "穿透 Control",
        "Pass Control",
    ),
    (
        "穿透 Alt",
        "穿透 Option",
        "Pass Option",
    ),
    (
        "一键写入 claude_desktop_config.json：通过 stdio 启动 clipx.exe --mcp-stdio，无需令牌。",
        "一键写入 claude_desktop_config.json：通过 stdio 启动 clipx --mcp-stdio，无需令牌。",
        "Writes claude_desktop_config.json: launches clipx --mcp-stdio over stdio; no token needed.",
    ),
    (
        "复制通用 stdio JSON 配置（command 为当前 clipx.exe，args 为 --mcp-stdio）。",
        "复制通用 stdio JSON 配置（command 为当前 clipx，args 为 --mcp-stdio）。",
        "Copies a generic stdio JSON config (command points to this clipx, args is --mcp-stdio).",
    ),
    (
        "Rust + GPUI 写成的 Windows 剪贴板管理器，支持文本/图片/文件历史、批量队列、行内补全与 OCR；老数据可在首次启动时自动导入。",
        "Rust + GPUI 写成的 原生剪贴板管理器，支持文本/图片/文件历史、批量队列、行内补全与 OCR；老数据可在首次启动时自动导入。",
        "A native clipboard manager written in Rust + GPUI, with text/image/file history, batch queue, inline completion and OCR; legacy data can be imported automatically on first launch.",
    ),
    (
        "MCP 服务：设置 → MCP 服务 或托盘菜单直达；默认关闭，开启后仅监听 127.0.0.1 并需 Bearer 令牌，支持 Streamable HTTP 与 --mcp-stdio",
        "MCP 服务：设置 → MCP 服务 或菜单栏菜单直达；默认关闭，开启后仅监听 127.0.0.1 并需 Bearer 令牌，支持 Streamable HTTP 与 --mcp-stdio",
        "MCP server: open Settings → MCP Server or the menu bar menu; off by default, listens on 127.0.0.1 only with a Bearer token, supports Streamable HTTP and --mcp-stdio",
    ),
    (
        "桌面常驻的队列环：单击呼出剪贴板、双击直接粘贴、右键切换队列模式与预览，不占任务栏也不抢焦点。",
        "桌面常驻的队列环：单击呼出剪贴板、双击直接粘贴、右键切换队列模式与预览，不占程序坞也不抢焦点。",
        "An always-on-desktop queue ring: click to open the clipboard, double-click to paste directly, right-click to switch queue modes and preview — no Dock clutter, no focus stealing.",
    ),
    (
        "Alt+/ 循环切换普通 → LIFO → FIFO；Alt+点击 入队，Enter 贴下一条，Ctrl+Enter 一次贴完全部。",
        "Option+/ 循环切换普通 → LIFO → FIFO；Option+点击 入队，Enter 贴下一条，Cmd+Enter 一次贴完全部。",
        "Option+/ cycles Normal → LIFO → FIFO; Option+Click to enqueue, Enter pastes the next item, Cmd+Enter pastes the whole queue.",
    ),
    (
        "输入增强五件套",
        "输入增强三件套",
        "Three system enhancers",
    ),
    (
        "文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR——后面可以逐项了解、启用并试用。",
        "文件夹快速跳转、文件快搜与 OCR——后面可以逐项了解、启用并试用。",
        "Folder jump, file quick search and OCR — each covered later so you can enable and try them.",
    ),
    (
        "桌面常驻的队列环：不占任务栏、不抢焦点，随时掌握剪贴板状态，点一下就能呼出面板。",
        "桌面常驻的队列环：不占程序坞、不抢焦点，随时掌握剪贴板状态，点一下就能呼出面板。",
        "An always-on-desktop queue ring: no Dock clutter, no focus stealing — see your clipboard status at a glance and open the panel with one click.",
    ),
    (
        "开启后常驻桌面右下角，可拖到任意顺手的位置；托盘右键菜单也能随时显示或隐藏。",
        "开启后常驻桌面右侧，可拖到任意顺手的位置；之后可在 设置 → 常规 里随时显示或隐藏。",
        "Once enabled it stays on the right side of the desktop and can be dragged anywhere handy; show or hide it anytime in Settings → General.",
    ),
    (
        "试用中：{m} 已开启并放入 {n} 条示例。按 Enter 逐条贴、Ctrl+Enter 一次贴完；点「结束试用」回到普通模式。",
        "试用中：{m} 已开启并放入 {n} 条示例。按 Enter 逐条贴、Cmd+Enter 一次贴完；点「结束试用」回到普通模式。",
        "Trying {m}: {n} samples queued. Enter pastes next, Cmd+Enter pastes all; “End trial” → Normal.",
    ),
    (
        "试用中：{m} 已开启（剪贴板暂无记录，无示例）。复制几条后 Alt+点击 入队试试，或点「结束试用」返回普通模式。",
        "试用中：{m} 已开启（剪贴板暂无记录，无示例）。复制几条后 Option+点击 入队试试，或点「结束试用」返回普通模式。",
        "Trying {m} (clipboard empty). Copy a few items and Option+Click to enqueue, or click “End trial”.",
    ),
    (
        "正常使用完全不用管它；想一次连续贴多条时再切过来：Alt+点击条目即可入队或出队，FIFO 取最早加入的一条，LIFO 取最新加入的一条，队首变化时自动预写回剪贴板。",
        "正常使用完全不用管它；想一次连续贴多条时再切过来：Option+点击条目即可入队或出队，FIFO 取最早加入的一条，LIFO 取最新加入的一条，队首变化时自动预写回剪贴板。",
        "You never need to touch it for everyday use. When you want to paste several items in a row, switch over: Option+Click an item to enqueue or dequeue it; FIFO takes the earliest added item and LIFO the latest, and the next item is pre-written to the clipboard whenever the head changes.",
    ),
    (
        "Alt+/ 循环切换 普通 → LIFO → FIFO，或在面板顶栏点模式标签；右键悬浮球也能切模式；双击条目始终直接粘贴、不入队",
        "Option+/ 循环切换 普通 → LIFO → FIFO，或在面板顶栏点模式标签；右键悬浮球也能切模式；双击条目始终直接粘贴、不入队",
        "Option+/ cycles Normal → LIFO → FIFO, or click the mode chips in the panel header; the floating ball's right-click menu switches modes too; double-clicking an item always pastes directly without enqueuing",
    ),
    (
        "Enter 粘贴下一条并出队 · Ctrl+Enter（或 Ctrl+Shift+V）按顺序一次贴完全部 · 贴完（开启自动回普通时）自动回到普通模式",
        "Enter 粘贴下一条并出队 · Cmd+Enter（或 Cmd+Shift+V）按顺序一次贴完全部 · 贴完（开启自动回普通时）自动回到普通模式",
        "Enter pastes the next item and dequeues it · Cmd+Enter (or Cmd+Shift+V) pastes the whole queue in order · once empty it returns to Normal automatically (when that option is on)",
    ),
    (
        "呼出面板的全局热键。出厂默认 Ctrl+`；它在 VS Code、终端、JetBrains 里常被占作「切换面板」，撞车就换成 Alt+`。",
        "呼出面板的全域快速鍵。出廠預設 Control+`；它在 VS Code、終端、JetBrains 裡常被佔作「切換面板」，撞車就換成 Option+`。",
        "The global hotkey that opens the panel. Ships with Control+`; editors, terminals and IDEs often use Control+` to toggle a panel, so switch to Option+` if it clashes.",
    ),
    (
        "Alt + `（少冲突）",
        "Option + `（少衝突）",
        "Option + ` (fewest clashes)",
    ),
    (
        "Ctrl + `（出厂默认）",
        "Control + `（出廠預設）",
        "Control + ` (factory default)",
    ),
    (
        "按住功能键点 ↑↓←→，或按住功能键连点呼出键（Alt+` / Ctrl+` / Win+V 均适用）",
        "按住功能鍵點 ↑↓←→，或按住功能鍵連點呼出鍵（Option+` / Control+` 均適用）",
        "Hold the modifier and press ↑↓←→, or hold it and tap the summon key (Option+` / Control+` both work)",
    ),
    (
        "呼出面板，按住 Alt 点几下 ↓，再松开 Alt 看它直接粘贴到当前窗口",
        "呼出面板，按住呼出键的修饰键点几下 ↓，再松开看它直接粘贴到当前窗口",
        "Open the panel, keep holding the hotkey modifier and tap ↓ a few times, then release it and watch it paste straight into your window",
    ),
    (
        "小贴士：富文本会按原 HTML 格式粘回 Word / 浏览器；在桌面或资源管理器直接粘贴文字 / 图片会自动落成时间戳文件（右键可随时改选「作为文件粘贴」或「粘贴为 JSON 文件」）。",
        "小贴士：富文本会按原 HTML 格式粘回 Word / 浏览器；在桌面或访达直接粘贴文字 / 图片会自动落成时间戳文件（右键可随时改选「作为文件粘贴」或「粘贴为 JSON 文件」）。",
        "Tip: rich text pastes back in its original HTML format into Word / browsers; pasting text or images on the desktop or in Finder automatically creates a timestamped file (right-click an item to pick “Paste as file” or “Paste as JSON file” instead).",
    ),
    (
        "Ctrl+1…9 快贴当前列表第 N 条（面板主键默认 Ctrl，可在设置改）；Shift+↑↓ 或 Shift/Ctrl+单击多选，Enter 一次连贴；Alt+单击入队，中键预览。",
        "Control+1…9 快貼目前清單第 N 條（面板主鍵預設 Control，可在設定改）；Shift+↑↓ 或 Shift/Cmd+單擊多選，Enter 一次連貼；Option+單擊入隊，中鍵預覽。",
        "Control+1…9 pastes the Nth item in the list (the panel modifier is Control by default and configurable); Shift+↑↓ or Shift/Cmd+click selects many, Enter pastes all; Option+click queues, middle-click previews.",
    ),
    (
        "方向键 / PgUp·PgDn / Home·End 导航；Space 预览、Ctrl+P 置顶、Del×2 删除；Tab 在 全部 → 文本 → 代码 → 图片 → 链接 → 颜色 → 文件 → 短语 八档间循环。",
        "方向鍵 / PgUp·PgDn / Home·End 導覽；Space 預覽、Control+P 置頂、fn+Delete×2 刪除；Tab 在 全部 → 文字 → 程式碼 → 圖片 → 連結 → 顏色 → 檔案 → 短語 八檔間循環。",
        "Arrows / PgUp·PgDn / Home·End move; Space previews, Control+P pins, fn+Delete×2 deletes; Tab cycles through all eight: All → Text → Code → Image → Link → Color → File → Snippet.",
    ),
    (
        "右键可编辑文本、OCR 粘贴、另存图片、复制路径、只看来自；可作文件 / JSON 粘贴，桌面或资源管理器直接粘贴自动落成时间戳文件。",
        "右键可编辑文本、OCR 粘贴、另存图片、复制路径、只看来自；可作文件 / JSON 粘贴，桌面或访达直接粘贴自动落成时间戳文件。",
        "Right-click to edit text, paste OCR, save image, copy path or filter by app; paste as file / JSON — pasting on desktop or Finder drops a timestamped file.",
    ),
    (
        "托盘一键暂停采集；退出可清空历史；支持标题 / 内容关键词过滤、排除应用不触发热键、历史导出 / 导入 JSON；敏感格式自动跳过。",
        "菜单栏一键暂停采集；退出可清空历史；支持标题 / 内容关键词过滤、排除应用不触发热键、历史导出 / 导入 JSON；敏感格式自动跳过。",
        "Pause capture from the menu bar; clear history on exit; title / content keyword filters, exclude apps from the hotkey, JSON export / import; sensitive formats skipped.",
    ),
    (
        "托盘右键",
        "菜单栏图标",
        "Menu bar",
    ),
    (
        "clipx 除了剪贴板，还内置五项系统级增强。下面逐项说明如何触发、如何操作、如何快速试用——需要哪项就打开哪项，开关立即生效。",
        "clipx 除了剪贴板，还内置三项系统级增强。下面逐项说明如何触发、如何操作、如何快速试用——需要哪项就打开哪项，开关立即生效。",
        "Beyond the clipboard, clipx ships three system-level enhancers. For each one below you'll see how to trigger it, how to use it and how to try it in seconds — turn on the ones you need; toggles apply immediately.",
    ),
    (
        "在任意打开 / 保存对话框里按 Ctrl+G",
        "在任意打开 / 保存对话框里按 Control+G",
        "Press Control+G in any Open / Save dialog",
    ),
    (
        "打开记事本「另存为」，按 Ctrl+G 输入「桌面」回车",
        "打开文本编辑「存储」，按 Control+G 输入「桌面」回车",
        "Open TextEdit → Save, press Control+G, type \"Desktop\" and hit Enter",
    ),
    (
        "在资源管理器里直接打字：当前文件夹优先，再搜全盘。",
        "在访达里直接打字：当前文件夹优先，再搜全盘。",
        "Just start typing in Finder: the current folder first, then the whole disk.",
    ),
    (
        "打开资源管理器窗口，直接敲中英文、拼音或首字母",
        "打开访达窗口，直接敲中英文、拼音或首字母",
        "Open a Finder window and type letters, pinyin or initials",
    ),
    (
        "↑↓ 选择 · ←→ 翻页 · Ctrl+1…9 快选 · Enter 定位 · Esc 关闭",
        "↑↓ 選擇 · ←→ 翻頁 · Cmd+數字 快選 · Enter 定位 · Esc 關閉",
        "↑↓ select · ←→ page · Ctrl+1…9 quick pick · Enter reveal · Esc close",
    ),
    (
        "预览窗格与空格预览还支持多文件逐文件切换、文档正文拖选复制（Ctrl+C 入历史）；所有开关都会即时保存，之后可在 设置 的对应插件页随时调整或查看详细选项。",
        "所有开关都会即时保存，之后可在 设置 的对应插件页随时调整或查看详细选项。",
        "Every toggle saves instantly; fine-tune or read more later on the matching plugin page in Settings.",
    ),
    (
        "先复制一句常用文字，启用后到记事本输入它的前 3 个字符，按 Tab 补全",
        "先复制一句常用文字，启用后到文本编辑输入它的前 3 个字符，按 Tab 补全",
        "Copy a phrase you use often, enable it, type its first 3 characters in TextEdit and press Tab to complete",
    ),
    (
        "↑↓ 选择 · Enter 全填 · Alt+1/2/3 分别填账号 / 密码 / 验证码 · Esc 关闭；Windows 支持空闲超时 / 系统锁屏自动锁定",
        "↑↓ 选择 · Enter 全填 · Option+1/2/3 分别填账号 / 密码 / 验证码 · Esc 关闭；支持空闲超时 / 系统锁屏自动锁定",
        "↑↓ select · Enter fill all · Option+1/2/3 fill username / password / code separately · Esc close; auto-lock on idle timeout or system lock",
    ),
    (
        "仅支持登录类条目的只读填充（不支持新建 / 编辑 / 删除条目）；支持 Bitwarden 官方云与 Vaultwarden 自建服务器；Windows 完整支持（浏览器站点严格匹配、自动锁定），macOS 支持识别与填充。",
        "仅支持登录类条目的只读填充（不支持新建 / 编辑 / 删除条目）；支持 Bitwarden 官方云与 Vaultwarden 自建服务器；支持浏览器站点严格匹配与自动锁定。",
        "Read-only fill for login items only (creating / editing / deleting items is not supported); works with Bitwarden cloud and self-hosted Vaultwarden; with strict browser site matching and auto-lock.",
    ),
    (
        "Ctrl+1…9 快贴前 9 条（主键默认 Ctrl，可在设置改）",
        "Control+1…9 快貼前 9 條（主鍵預設 Control，可在設定改）",
        "Control+1…9 pastes one of the first 9 items (the panel modifier is Control by default, configurable)",
    ),
    (
        "↑↓ 选择 · ←→ / PgUp/Dn 翻页 · Home/End 首尾",
        "↑↓ 選擇 · ←→ / PgUp/Dn 翻頁 · Home/End 首尾",
        "↑↓ select · ←→ / PgUp/Dn page · Home/End first & last",
    ),
    (
        "Enter 粘贴（多选连贴；队列模式贴队首） · Ctrl+Enter 换行连贴/队列全贴",
        "Enter 貼上（多選連貼；佇列模式貼隊首） · Control+Enter 換行連貼/佇列全貼",
        "Enter pastes (multi-select pastes all; queue mode pastes the head) · Control+Enter pastes line by line / flushes the whole queue",
    ),
    (
        "Shift+Enter 粘贴图片 OCR 文字",
        "Shift+Enter 貼上圖片 OCR 文字",
        "Shift+Enter pastes OCR text of an image",
    ),
    (
        "Tab 依次切八种类型（含代码 / 链接 / 颜色 / 短语）· 主键+Tab 仅看短语",
        "Tab 依次切八種類型（含程式碼 / 連結 / 顏色 / 短語）· 主鍵+Tab 僅看短語",
        "Tab walks all eight types (incl. Code / Link / Color / Snippet) · modifier+Tab snippets only",
    ),
    (
        "a-z 拼音搜索 · Space/中键 预览",
        "a-z 拼音搜尋 · Space/中鍵 預覽",
        "a-z pinyin search · Space / middle-click previews",
    ),
    (
        "Shift+↑↓ / Shift+单击 连选 · Ctrl+单击 加减",
        "Shift+↑↓ / Shift+單擊 連選 · Cmd+單擊 加減",
        "Shift+↑↓ / Shift+click extends · Cmd+click toggles",
    ),
    (
        "Del×2 删除 · Alt/按住呼出键+单击 入队",
        "fn+Delete×2 刪除 · Option/按住呼出鍵+單擊 入隊",
        "fn+Delete×2 deletes · Option / hold the hotkey + click queues",
    ),
    (
        "Esc 关菜单/预览/搜索/面板",
        "Esc 關選單/預覽/搜尋/面板",
        "Esc closes menu / preview / search / panel",
    ),
    (
        "以后可在 托盘右键 → 新手引导 重新打开本页",
        "以后可在 菜单栏 → 新手引导 重新打开本页",
        "You can reopen this tour anytime from the menu bar → Feature tour",
    ),
];

const EN: &[(&str, &str)] = &[
    ("主面板：Ctrl+` 呼出 · ↑↓ 选择 · Enter 粘贴 · Space 预览 / 检索态分词 · Del 删除 · Ctrl+P 置顶 · Tab 切换模式。托盘图标左键单击 = 显示 / 隐藏。", "Panel: Ctrl+` opens · ↑↓ select · Enter pastes · Space previews / tokenizes · Del deletes · Ctrl+P pins · Tab switches mode. Left-click the tray icon to show / hide."),
    ("Shift+Insert（macOS 同 Cmd+V）", "Shift+Insert (same as Cmd+V on macOS)"),
    ("macOS 统一使用 Cmd+V 粘贴", "macOS always pastes with Cmd+V"),
    ("此插件仅支持 Windows 资源管理器，macOS 上开启不会生效。", "This plugin only supports Windows Explorer and has no effect on macOS."),
    // ---- 下拉候选项 ----
    ("录制组合键…", "Record shortcut…"),
    ("跟随系统", "System"),
    ("暗色", "Dark"),
    ("亮色", "Light"),
    ("光标处", "At caret"),
    ("鼠标处", "At mouse"),
    ("任意点击隐藏", "Click anywhere to hide"),
    ("仅切换应用隐藏", "Only when switching apps"),
    ("小", "Small"),
    ("标准", "Standard"),
    ("大", "Large"),
    ("跟随对话框", "Follow dialog"),
    ("跟随鼠标", "Follow mouse"),
    ("从资源管理器打开", "Open in Explorer"),
    ("直接打开", "Open directly"),
    ("跟随资源管理器", "Follow Explorer"),
    ("系统引擎", "System engine"),
    ("高精度拓展包", "High-accuracy pack"),
    ("自动", "Auto"),
    // ---- 剪贴板组 ----
    ("采集与呼出", "Capture & summon"),
    (
        "主面板：Ctrl+` 呼出 · ↑↓ 选择 · Enter 粘贴 · Space 预览 / 检索态分词 · Del 删除 · Ctrl+P 置顶 · Tab 切换模式。托盘图标左键单击 = 显示 / 隐藏。",
        "Main panel: Ctrl+` summons · ↑↓ select · Enter paste · Space preview / tokenize while searching · Del delete · Ctrl+P pin · Tab switch mode. Left-click the tray icon = show / hide.",
    ),
    ("剪贴板历史采集", "Capture clipboard history"),
    ("关则停新入库（托盘暂停/继续同效）", "Off stops recording new items (same as tray Pause / Resume)"),
    ("呼出快捷键", "Summon hotkey"),
    ("批量模式切换", "Batch mode toggle"),
    ("向上翻页", "Page up"),
    ("向下翻页", "Page down"),
    ("面板主键", "Panel modifier"),
    ("数字快贴 / 短语过滤", "Quick paste digits / phrase filter"),
    ("每次翻页条数", "Items per page"),
    ("外观", "Appearance"),
    ("外观主题", "Theme"),
    ("不透明度", "Opacity"),
    ("面板宽度", "Panel width"),
    ("面板最大高度", "Panel max height"),
    ("预览行数", "Preview lines"),
    ("弹出位置", "Popup position"),
    ("粘贴行为", "Paste behaviour"),
    ("点击外部隐藏", "Hide on outside click"),
    ("粘贴模式", "Paste mode"),
    ("终端目标自动改用 Shift+Insert", "Terminals automatically use Shift+Insert"),
    ("双击才粘贴", "Double-click to paste"),
    ("开 = 单击仅选中", "On = single click only selects"),
    ("双击间隔阈值", "Double-click threshold"),
    ("毫秒（150 ~ 1000）；列表与悬浮球判定双击的最大间隔", "Milliseconds (150–1000); max interval for double-click in the list and floating ball"),
    ("粘贴后置顶", "Move to top after paste"),
    ("开 = 贴过的条目排到最上（对齐老版）", "On = pasted items move to the top (legacy behaviour)"),
    ("模拟粘贴", "Simulate paste"),
    ("写回后向目标窗发送粘贴键", "Send the paste key to the target window after writing back"),
    ("粘贴到文件", "Paste as file"),
    ("桌面/资源管理器无输入框时，文本图片落成时间戳文件再粘", "When desktop/Explorer has no input box, save text or images as timestamped files and paste them"),
    ("替换系统 Win+V", "Replace system Win+V"),
    ("批量队列", "Batch queue"),
    ("文本批量合并粘贴", "Merge adjacent text when pasting in batch"),
    ("相邻纯文本合一段；关则逐条", "Merge adjacent plain text into one block; off = one by one"),
    ("队列贴完后回普通模式", "Return to normal mode when the queue is empty"),
    ("队列状态浮窗", "Queue HUD"),
    ("FIFO/LIFO 时在插入点旁显示剩余条数与下一条（与行内补全互斥）", "Shows remaining count and the next item near the caret in FIFO/LIFO mode (exclusive with inline completion)"),
    ("浮窗跟随平滑动画", "Smooth HUD follow animation"),
    ("插入点/选区变化时行内补全与队列浮窗平滑滑动；关则直接跳位", "Inline completion and queue HUD glide smoothly when the caret or selection moves; off = jump directly"),
    ("剪贴板", "Clipboard"),
    ("呼出、外观与粘贴行为。", "Summon, appearance and paste behaviour."),
    // ---- 记录与检索 ----
    ("记录容量与保留", "Capacity & retention"),
    ("最大记录数", "Max items"),
    ("最大图片条数", "Max image items"),
    ("0 = 不限制，上限 5000", "0 = unlimited, up to 5000"),
    ("单图体积上限", "Max size per image"),
    ("字节", "bytes"),
    ("历史保留天数", "History retention (days)"),
    ("0 = 不限制；超期条目下次启动清理", "0 = unlimited; expired items are pruned on next launch"),
    ("不记录过滤", "Ignore filters"),
    ("不记录标题含", "Skip when title contains"),
    ("空格/逗号分隔多词；命中即整条丢弃", "Space/comma separated keywords; a match drops the whole item"),
    ("不记录内容含", "Skip when content contains"),
    ("仅文本；空格/逗号分隔多词", "Text only; space/comma separated keywords"),
    ("搜索", "Search"),
    ("全文深搜", "Deep full-text search"),
    ("开则扫正文与 OCR", "On = also scan body text and OCR"),
    ("记录与检索", "History & search"),
    ("存多少、怎么找、快捷短语。", "Capacity, search and quick phrases."),
    ("快捷短语", "Quick phrases"),
    // ---- 常规 ----
    ("开机自启动", "Launch at startup"),
    ("显示悬浮球", "Show floating ball"),
    ("桌面常驻队列环，可拖到任意位置，点一下呼出剪贴板", "Always-on desktop queue ring; drag it anywhere, click to summon the clipboard"),
    ("悬浮环尺寸", "Floating ring size"),
    ("小 / 标准 / 大，对应设计 42 / 64 / 96 基准", "Small / Standard / Large, matching 42 / 64 / 96 design bases"),
    ("环心显示内容预览", "Show content preview in ring centre"),
    (
        "开 = 环心展示图片缩略图、文本摘要、域名、色块等内容预览；关（默认）只展示粘贴类型（图片/文本/代码/链接/颜色/文件扩展名）",
        "On = show image thumbnail, text summary, domain or colour swatch in the ring centre; off (default) shows only the paste type (image / text / code / link / colour / file extension)",
    ),
    ("强制自绘通知", "Force in-app notifications"),
    ("忽略系统通知，始终用应用内提示条（右下角、跟随所在屏）", "Ignore system notifications and always use in-app toasts (bottom-right, on the active screen)"),
    ("以管理员身份启动", "Run as administrator"),
    ("每次启动弹 UAC", "Shows a UAC prompt on every launch"),
    ("显示菜单栏图标", "Show menu bar icon"),
    ("关闭后图标隐藏，用热键呼出剪贴板，设置在窗口右上「更多」菜单里", "When hidden, summon the clipboard with the hotkey; settings live in the top-right \"More\" menu"),
    ("启动与悬浮球", "Startup & floating ball"),
    ("数据与维护", "Data & maintenance"),
    ("导出文件是历史库的完整副本，可在另一台机器上用「导入历史」合并回来（按内容去重）。", "An export is a full copy of the history database; merge it back on another machine with \"Import history\" (deduplicated by content)."),
    ("导出历史", "Export history"),
    ("导出历史…", "Export history…"),
    ("导入历史", "Import history"),
    ("导入历史…", "Import history…"),
    ("数据目录", "Data folder"),
    ("打开数据目录", "Open data folder"),
    ("退出时清空历史", "Clear history on exit"),
    ("仅清历史，短语保留", "History only; phrases are kept"),
    ("危险操作", "Danger zone"),
    ("下面的操作不可撤销。清空只影响历史记录，快捷短语会保留。", "The actions below cannot be undone. Clearing only affects history; quick phrases are kept."),
    ("历史记录", "History"),
    ("两段确认，防误触", "Two-step confirmation to prevent accidents"),
    ("再次点击确认清空", "Click again to confirm clearing"),
    ("清空历史", "Clear history"),
    ("非固定历史", "Unpinned history"),
    ("只清理未固定的，置顶保留", "Only unpinned items are removed; pinned items stay"),
    ("再次点击确认清理", "Click again to confirm"),
    ("清理非固定历史", "Clear unpinned history"),
    ("常规", "General"),
    ("启动、数据维护、危险操作。", "Startup, maintenance and danger zone."),
    ("界面", "Interface"),
    ("界面语言", "Interface language"),
    ("立即生效，也决定新手引导与托盘菜单的语言", "Applies immediately; also used by onboarding and the tray menu"),
    // ---- 文件夹跳转 ----
    ("启用跳转", "Enable file jump"),
    ("关则不检测对话框", "Off = do not detect file dialogs"),
    ("跳转快捷键", "Jump hotkey"),
    ("列表延时", "Picker delay"),
    ("0~10000 ms，延时内再按直跳预选项", "0–10000 ms; press again within the delay to jump to the preselected item"),
    ("对话框打开时自动弹出", "Auto-open when a dialog appears"),
    ("自动跳转到最佳路径", "Auto-jump to the best path"),
    ("直跳首条，同框只跳一次", "Jump to the first match; once per dialog"),
    ("切回时自动同步路径", "Auto-sync path when returning"),
    ("跳转列表跟随", "Picker follows"),
    ("基础", "Basics"),
    ("跳转与搜索", "Jump & search"),
    ("Shell 注入跳转", "Shell-injected navigation"),
    ("关则只模拟地址栏；WPS 恒不注入", "Off = only simulate the address bar; WPS is never injected"),
    ("全盘搜索补充", "Supplement with full-disk search"),
    ("当前目录优先，再补全盘命中", "Current folder first, then full-disk matches"),
    ("全盘搜索索引", "Full-disk search index"),
    ("都没运行则用内置目录递归（深度 3）", "Falls back to a built-in directory walk (depth 3) when neither is running"),
    ("常用路径", "Favourite paths"),
    ("常用路径最大数量", "Max favourite paths"),
    ("自动加入常用阈值", "Auto-add threshold"),
    ("确认 N 次后入库", "Added after N confirmations"),
    ("自定义对话框", "Custom dialogs"),
    ("内置识别不到的「打开 / 保存」窗口，按类名 + 进程名匹配。点「探测文件对话框」抓当前前台窗口，再把结果填进来。", "For \"Open / Save\" windows that are not recognised, match by class name + process name. Click \"Probe file dialog\" to capture the foreground window, then fill in the result."),
    ("探测文件对话框", "Probe file dialog"),
    ("导入合并", "Import & merge"),
    ("导入（合并）", "Import (merge)"),
    ("导出全部", "Export all"),
    ("导入文件路径", "Import file path"),
    ("存储文件：{}", "Store file: {}"),
    ("窗口列表（删完即时生效）：", "Window list (deletions apply immediately):"),
    ("文件夹跳转", "Folder jump"),
    ("打开/保存框直跳目录；全部选项都在这里。", "Jump straight to folders in Open/Save dialogs; every option lives here."),
    // ---- 快速查找 ----
    ("快速查找", "Quick find"),
    ("启用快速查找", "Enable quick find"),
    ("关则资源管理器内打字无反应", "Off = typing in Explorer does nothing"),
    ("弹窗跟随", "Popup follows"),
    ("选中操作", "Selection action"),
    ("筛选最大条数", "Max filtered results"),
    ("资源管理器快速查找", "Explorer quick find"),
    ("资源管理器内键入即搜（Everything / FindX）。", "Type in Explorer to search instantly (Everything / FindX)."),
    // ---- 行内补全 ----
    ("行内补全", "Inline completion"),
    ("启用行内补全", "Enable inline completion"),
    ("收藏优先，其次常用；默认关", "Favourites first, then frequent; off by default"),
    ("触发长度", "Trigger length"),
    ("2 ~ 8 个字符", "2–8 characters"),
    ("候选条数", "Suggestions"),
    ("1 ~ 20（超过 8 条开窗滚动）", "1–20 (scrolls when more than 8)"),
    ("匹配方式", "Match mode"),
    ("智能=前缀优先+拼音辅助；仅前缀=更少打扰；包含=更积极", "Smart = prefix first + pinyin assist; Prefix = least noise; Contains = more eager"),
    ("智能", "Smart"),
    ("仅原文前缀", "Prefix only"),
    ("包含", "Contains"),
    ("终端里也启用", "Also enable in terminals"),
    ("默认开；TUI 全屏程序里捣乱就关", "On by default; turn off if it interferes with full-screen TUIs"),
    ("排除应用", "Excluded apps"),
    ("逗号或空格分隔，命中进程名时不弹出（如 WeChat, code）", "Comma or space separated; never pop up in matching process names (e.g. WeChat, code)"),
    ("排查：Data/inline_focus.log 记录守卫原因/锚点耗时/接受结果（需 CLIPX_DEBUG=1，不含键入原文）。", "Troubleshooting: Data/inline_focus.log records guard reasons / anchor latency / accept results (requires CLIPX_DEBUG=1; typed text is never logged)."),
    ("任意应用打字时跟随补全（实验性）。", "Completion that follows your typing in any app (experimental)."),
    ("默认关；任意应用打字时跟随补全，前缀优先，拼音/子串命中只显示计数入口。", "Off by default; follows your typing in any app, prefix matches first, pinyin/substring hits only show a count entry."),
    // ---- OCR ----
    ("图片文字识别", "Image OCR"),
    ("关后停新图 OCR，旧结果保留", "Off = stop OCR for new images; existing results are kept"),
    ("OCR 引擎", "OCR engine"),
    ("自动=有精度引擎用精度引擎；切换需重启", "Auto = use the high-accuracy engine when available; switching needs a restart"),
    ("OCR 拓展", "OCR pack"),
    ("截图图中文字可搜；精度引擎模型随标准构建，下载后需重启生效。", "Text in screenshots becomes searchable; the high-accuracy models ship with the standard build and take effect after download + restart."),
    // ---- 预览窗格 ----
    ("资源管理器预览窗格", "Explorer preview pane"),
    ("注册为当前用户的系统预览处理器：在资源管理器预览窗格中直接预览图片、文档与纯文本", "Registers as a per-user preview handler: preview images, documents and plain text right in the Explorer preview pane"),
    ("缺少 clipx_preview_handler.dll，插件未生效；请重新安装完整版本。", "clipx_preview_handler.dll is missing, the plugin is inactive; please reinstall the full package."),
    ("尚未完成注册：请尝试关闭后重新开启此插件。", "Registration is incomplete: try turning this plugin off and on again."),
    ("已注册为当前用户预览处理器 · 支持 {} 种格式（图片 / 文档 / 文本代码）", "Registered as per-user preview handler · {} formats supported (images / documents / text & code)"),
    ("未启用。开启后 Clipx 将接管所支持格式的资源管理器预览窗格；关闭时自动恢复原预览器映射。", "Disabled. When enabled, Clipx takes over the Explorer preview pane for supported formats; disabling restores the original handler mapping."),
    ("预览窗格", "Preview pane"),
    ("把 Clipx 的文档/图片预览能力注册为系统 IPreviewHandler，资源管理器预览窗格与预览按钮直接生效。", "Registers Clipx document/image preview as a system IPreviewHandler, powering the Explorer preview pane and preview button."),
    // ---- 空格预览 ----
    ("空格快速预览", "Space quick preview"),
    ("在资源管理器选中文件后按空格弹出预览浮窗；再按空格或 Esc 关闭，点击/切换窗口自动收起", "Select a file in Explorer and press Space to open a Quick Look-style floating preview; press Space or Esc again to close, or click/switch windows to dismiss"),
    ("检测到冲突：{conflict}。空格键可能被双方同时响应，建议在对方设置中关闭空格预览或关闭本插件。", "Conflict detected: {conflict}. Space may be handled by both; turn off space preview in the other app or disable this plugin."),
    ("潜在冲突：{potential}。若两者同时响应空格，请在对方设置里关闭空格预览。", "Potential conflict: {potential}. If both react to Space, turn off space preview in the other app."),
    ("未检测到正在运行的空格预览冲突软件。", "No running space-preview conflict software detected."),
    ("支持资源管理器文件列表：图片、PDF、Office/Markdown/文本代码等；预览同时沿用剪贴板外观主题。", "Works in Explorer file lists: images, PDF, Office/Markdown/text & code, etc. The preview follows the clipboard theme."),
    ("未启用。开启后在资源管理器文件列表选中任意支持格式的文件按空格即可弹出预览。", "Disabled. When enabled, select any supported file in Explorer and press Space to preview it."),
    ("空格预览", "Space preview"),
    ("Quick Look 式资源管理器空格浮窗预览；可检测 PowerToys Peek / QuickLook / Seer 等空格预览冲突软件并提醒。", "Quick Look-style floating preview in Explorer; detects and warns about space-preview conflicts such as PowerToys Peek / QuickLook / Seer."),
    // ---- 密码库 ----
    ("未检测", "Not detected"),
    ("已解锁", "Unlocked"),
    ("已锁定", "Locked"),
    ("执行中…", "Working…"),
    ("密码库", "Vault"),
    ("启用密码库", "Enable vault"),
    ("关则热键/钥匙按钮/`bw ` 搜索与后台探活全停", "Off = hotkey, key button, `bw ` search and background probing all stop"),
    ("已关闭：开启后此处按状态展示登录 / 解锁入口。", "Disabled: once enabled, login / unlock entries appear here depending on status."),
    ("未安装 Bitwarden CLI——下载后即可登录使用（官方 OSS 包，SHA256 校验）。", "Bitwarden CLI is not installed — download it to sign in (official OSS build, SHA256 verified)."),
    ("正在下载… {}%", "Downloading… {}%"),
    ("下载 Bitwarden CLI", "Download Bitwarden CLI"),
    ("约 40MB；进度见右下角提示条与本页，完成后自动启用", "About 40MB; progress shows in the bottom-right toast and on this page; enabled automatically when done"),
    ("下载", "Download"),
    ("已自行安装？把 bw 所在目录加进 PATH，或展开高级配置填 CLI 路径。", "Installed it yourself? Add bw's folder to PATH, or expand Advanced to set the CLI path."),
    ("当前：{vault_status}", "Current: {vault_status}"),
    ("登录", "Sign in"),
    ("弹窗输入邮箱与主密码，支持二次验证码；自建服务器在弹窗里配", "Enter email and master password in a dialog; 2FA codes supported; self-hosted servers are configured there too"),
    ("解锁", "Unlock"),
    ("同步", "Sync"),
    ("手动拉取远端更新（登录成功会自动同步一次）", "Pull remote updates manually (a successful sign-in syncs once automatically)"),
    ("登出", "Sign out"),
    ("清除 bw 登录态与内存会话", "Clear bw login state and in-memory session"),
    ("锁定", "Lock"),
    ("丢弃内存会话并锁库（daemon 一并锁）", "Drop the in-memory session and lock the vault (and the daemon)"),
    ("手动拉取远端更新", "Pull remote updates manually"),
    ("vault_stage_effective 已回退 Unknown", "vault_stage_effective fell back to Unknown"),
    ("上次操作：{msg}", "Last action: {msg}"),
    ("状态与操作", "Status & actions"),
    ("高级配置", "Advanced"),
    ("服务器 / 账号邮箱 / CLI 路径 / 自动填充热键 / 记住设备 / 逐字模式", "Server / account email / CLI path / autofill hotkey / remember device / type-out mode"),
    ("收起", "Collapse"),
    ("展开", "Expand"),
    ("服务器地址", "Server URL"),
    ("空=官方；自建 Vaultwarden 填 URL（登录弹窗里也可改）", "Empty = official; enter your Vaultwarden URL here (also editable in the sign-in dialog)"),
    ("账号邮箱", "Account email"),
    ("登录弹窗预填用；主密码永不保存", "Prefills the sign-in dialog; the master password is never stored"),
    ("CLI 路径", "CLI path"),
    ("默认 bw（内建包就绪自动跟随）；改完即时重建会话", "Defaults to bw (follows the bundled package automatically); changing it rebuilds the session immediately"),
    ("记住此设备", "Remember this device"),
    ("输入框辅助", "Inline field help"),
    ("输入框内填充", "Fill inside input fields"),
    ("在任意应用的账号/密码框旁显示钥匙按钮，按需弹出匹配登录项；关闭时完全不介入输入框，只用主窗检索（Ctrl+Alt+L）", "Shows a key button beside username/password fields in any app, with matched logins on demand; off = never touches input fields, main-window search only (Ctrl+Alt+L)"),
    ("贴框自动弹出", "Auto-popup on login fields"),
    ("焦点落在账号/密码框时自动贴框弹出候选；关则只留钥匙按钮手动入口", "Shows suggestions beneath focused username/password fields; off = only the key button entry"),
    ("焦点落在账号/密码框时自动贴框弹出候选（Bitwarden 插件形态）；关则只留钥匙按钮手动入口", "Shows suggestions beneath focused username/password fields (like the Bitwarden extension); off = only the key button entry"),
    ("主窗检索", "Main-window search"),
    ("`bw ` 前缀 + 非输入框热键的大窗快选；关掉后只走填充窗与行内", "`bw ` prefix plus hotkey quick-pick outside inputs; off = only the inline fill popup"),
    ("自定义匹配词", "Custom match words"),
    ("空格分隔；命中标题/进程/条目/URI 即强匹配（中文名遇英文页时填一次）", "Space separated; a hit in title/process/item/URI counts as a strong match (fill once for Chinese names on English pages)"),
    ("自动填充热键", "Autofill hotkey"),
    ("逐字打出", "Type-out mode"),
    ("序列不用剪贴板（RDP/禁粘贴框开；TOTP 续拷仍走剪贴板）", "Types the sequence without the clipboard (for RDP/blocked paste boxes; TOTP still copies via clipboard)"),
    ("清除关联记忆", "Clear app associations"),
    ("清空已记住的应用→条目关系，下次填充会重新记录", "Forget remembered app-to-item links; they will be relearned on next fill"),
    ("清除", "Clear"),
    ("应用关联记忆：暂无（填充成功一次后自动记住应用→条目）", "App associations: none yet (each successful fill remembers the app → item link)"),
    ("应用关联记忆：{items}{more}", "App associations: {items}{more}"),
    ("等 {n} 项", "and {n} more"),
    ("应用关联记忆已是空的", "App associations are already empty"),
    ("已清除应用关联记忆", "App associations cleared"),
    ("下一步：点「登录」输入邮箱与主密码完成一次登录。", "Next: click Sign in and enter your email and master password once."),
    ("下一步：点「解锁」输入主密码（记住设备开着可用系统快捷解锁）。", "Next: click Unlock and enter your master password (or use system quick unlock if Remember this device is on)."),
    ("已解锁：在登录框按热键或贴框填充；离开电脑前可点「锁定」。", "Unlocked: use the hotkey or inline popup in login fields; click Lock before leaving your computer."),
    ("自动探活失败：请检查网络、服务器地址或 CLI 路径后重试；可先运行自检查看 CLI 版本、状态与 bw serve 健康。", "Auto-probe failed: check your network, server URL, or CLI path and retry; run Self-check to inspect CLI version, status, and bw serve health."),
    ("重试", "Retry"),
    ("重新探活密码库状态（不改登录态，不泄露任何秘密）", "Re-probe vault status (does not change login state or reveal any secret)"),
    ("运行自检", "Run self-check"),
    ("检查 CLI 版本、状态、bw serve 健康与最近错误（只读，不泄露任何密码/条目）", "Check CLI version, status, bw serve health, and last error (read-only, reveals no passwords or items)"),
    ("开始运行密码库自检…", "Running vault self-check…"),
    ("密码库自检完成：{msg}", "Vault self-check finished: {msg}"),
    ("正在重新探活密码库状态…", "Re-probing vault status…"),
    ("自动锁定", "Auto-lock"),
    ("空闲达到该时长或系统锁屏后自动锁定密码库并清空缓存/关闭填充窗；0=关闭", "Lock the vault automatically after this much idle time or when the system locks, clearing cache and closing the fill popup; 0 = off"),
    ("关闭", "Off"),
    ("5 分钟", "5 minutes"),
    ("10 分钟", "10 minutes"),
    ("15 分钟", "15 minutes"),
    ("30 分钟", "30 minutes"),
    ("60 分钟", "60 minutes"),
    ("密码库已自动锁定（空闲超时）", "Vault auto-locked (idle timeout)"),
    ("密码库已自动锁定（系统锁屏）", "Vault auto-locked (system locked)"),
    ("Bitwarden / Vaultwarden 只读填充；按当前状态展示入口（登录/解锁走独立弹窗，支持二次验证码）。", "Read-only fill for Bitwarden / Vaultwarden; entries follow the current stage (sign-in/unlock use a separate dialog with 2FA support)."),
    // ---- 高级 ----
    ("按键穿透", "Key passthrough"),
    ("面板开时把键交给外部钩子", "Hand keys to external hooks while the panel is open"),
    ("穿透哪些修饰键", "Modifiers to pass through"),
    ("穿透 Caps", "Pass Caps"),
    ("穿透 Shift", "Pass Shift"),
    ("穿透 Ctrl", "Pass Ctrl"),
    ("穿透 Alt", "Pass Alt"),
    ("穿透 Win", "Pass Win"),
    ("面板内按键与规则录制", "Panel keys & rule recording"),
    ("保留面板导航键", "Keep panel navigation keys"),
    ("穿透规则录制", "Record passthrough rule"),
    ("穿透规则", "Passthrough rules"),
    ("高级", "Advanced"),
    ("按键穿透与掩码（含排除名单与规则列表）。", "Key passthrough and masks (with exclusion list and rule list)."),
    ("排除应用", "Excluded apps"),
    ("前台属于这些进程时，全局热键不触发", "Global hotkeys are ignored while these processes are in the foreground"),
    ("最近进程", "Recent processes"),
    ("添加到排除", "Add to excluded"),
    ("删除", "Delete"),
    ("已收录窗口", "Captured windows"),
    // ---- 关于 ----
    ("版本信息", "Version info"),
    ("Rust + GPUI 写成的 Windows 剪贴板管理器，支持文本/图片/文件历史、批量队列、行内补全与 OCR；老数据可在首次启动时自动导入。", "A Windows clipboard manager written in Rust + GPUI, with text/image/file history, batch queue, inline completion and OCR; legacy data can be imported automatically on first launch."),
    ("当前版本：{}", "Current version: {}"),
    ("构建：{}", "Build: {}"),
    ("数据目录：{data_dir}", "Data folder: {data_dir}"),
    ("更新：尚未检查", "Updates: not checked yet"),
    ("检查更新", "Check for updates"),
    ("更新中…", "Updating…"),
    ("下载并安装", "Download & install"),
    ("下载页", "Releases page"),
    ("项目主页", "Project home"),
    ("启动时自动检查更新", "Check for updates at startup"),
    ("发现新版本时自动下载并安装", "Download and install new versions automatically"),
    ("关闭自动安装时，发现新版本会提示你，点上方「下载并安装」才执行。", "With auto-install off, new versions only prompt you; click \"Download & install\" above to proceed."),
    ("更新与下载", "Updates & downloads"),
    ("关于", "About"),
    ("版本、更新、数据目录（含老版迁移卡片）。", "Version, updates and data folder (with legacy migration card)."),
    // ---- 设置窗 chrome ----
    ("Clipx 设置", "Clipx Settings"),
    ("Clipx 密码库", "Clipx Vault"),
    ("Clipx 引导", "Clipx Tour"),
    ("(空) → {}", "(empty) → {}"),
    ("按下快捷键… Esc 取消", "Press shortcut… Esc to cancel"),
    ("设置", "Settings"),
    ("插件", "Plugins"),
    ("其他", "Other"),
    ("共 {} 项", "{} items"),
    ("状态：{}", "Status: {}"),
    ("新增空短语", "Add blank phrase"),
    ("删除选中", "Delete selected"),
    ("触发词", "Trigger"),
    ("正文", "Content"),
    ("老版 ClipboardX 迁移收尾", "Legacy ClipboardX migration wrap-up"),
    ("处理中…", "Working…"),
    ("停用老版开机自启", "Disable legacy autostart"),
    ("停用只移除开机自启，不动老版程序与历史数据。确认历史已导入后，可运行老版卸载程序——卸载时选「否」保留数据，切勿选「是」（会一并删除历史库）。", "Disabling only removes autostart; the legacy app and its data are untouched. After confirming your history is imported, run the legacy uninstaller and choose \"No\" to keep data — never choose \"Yes\" (it deletes the history database)."),
    ("左侧选条目，右侧调；所有改动即时生效并落盘（危险操作二次确认），无需保存。", "Pick a section on the left and adjust on the right; every change applies and saves immediately (danger actions ask twice). No Save button needed."),
    ("按下快捷键…", "Press a shortcut…"),
    ("Esc 取消", "Esc to cancel"),
    // ---- MCP 服务 ----
    ("MCP 服务", "MCP Server"),
    ("把本机剪贴板历史以只读 MCP 工具提供给 Claude Desktop、Cursor、VS Code、Windsurf 等 Agent；支持本机 HTTP 与 stdio，并可一键写入客户端配置。", "Expose local clipboard history to Claude Desktop, Cursor, VS Code, Windsurf and other agents as read-only MCP tools. Supports loopback HTTP and stdio, with one-click client setup."),
    ("服务状态", "Service status"),
    ("启用 MCP 服务", "Enable MCP server"),
    ("开启本机只读 MCP HTTP 端点（Streamable HTTP + Bearer 令牌）；仅监听 127.0.0.1，不写剪贴板与数据库。", "Start a loopback-only read-only MCP HTTP endpoint (Streamable HTTP + Bearer token). Listens on 127.0.0.1 only and never modifies the clipboard or database."),
    ("监听端口", "Listen port"),
    ("1024–65535，默认 52888；保存后立即按新端口重启 HTTP 服务。", "1024–65535, default 52888. The HTTP server restarts on the new port as soon as the value is saved."),
    ("当前未启用。开启后在本机 127.0.0.1:{port} 启动只读 MCP 端点（/mcp），自动生成访问令牌。", "Disabled. When enabled, a read-only MCP endpoint (/mcp) starts on 127.0.0.1:{port} with an auto-generated access token."),
    ("启动失败：{err}。HTTP 服务未运行；请检查端口是否被占用，或更换端口 / 点击下方「重启服务」。", "Failed to start: {err}. The HTTP server is not running; check whether the port is in use, change the port, or click \"Restart server\" below."),
    ("运行中 · {url} · 仅本机回环 · Bearer 令牌认证", "Running · {url} · loopback only · Bearer token auth"),
    ("本进程 HTTP 服务统计：请求 {requests} 次 · 工具调用 {calls} 次 · 会话 {sessions} 个", "HTTP server stats (this process): {requests} requests · {calls} tool calls · {sessions} sessions"),
    ("服务尚未运行：点击「重启服务」重试（端点 {url}）。", "Server is not running yet: click \"Restart server\" to retry (endpoint {url})."),
    ("重启服务", "Restart server"),
    ("立即重启 MCP HTTP 服务（不改变端口与令牌）。", "Restart the MCP HTTP server now without changing the port or token."),
    ("安全说明：只监听 127.0.0.1，不对局域网开放；访问令牌自动生成并保存在本机设置中，仅在写入客户端配置或复制配置时出现，不在界面明文展示。", "Security: listens on 127.0.0.1 only (not exposed to the LAN). The access token is generated automatically and stored in local settings; it appears only in written/copied client configs, never in plain text in the UI."),
    ("工具一览", "Available tools"),
    ("list_recent_clipboard — 最近条目（limit / kind / pinned_only / cursor）", "list_recent_clipboard — recent items (limit / kind / pinned_only / cursor)"),
    ("search_clipboard — 全文与 OCR 检索（query / kind / limit / pinned_only / source_app）", "search_clipboard — full-text and OCR search (query / kind / limit / pinned_only / source_app)"),
    ("get_clipboard_item — 条目详情：全文/富文本、文件列表、图片尺寸与 OCR 文本（id / max_chars）", "get_clipboard_item — item details: full text/rich text, file list, image size and OCR text (id / max_chars)"),
    ("get_clipboard_stats — 总数、置顶数、各类型数量与来源数", "get_clipboard_stats — total, pinned, counts by kind and source count"),
    ("list_clipboard_sources — 历史中出现过的来源应用", "list_clipboard_sources — source apps seen in history"),
    ("全部工具只读：不修改剪贴板、不写入或删除历史；正文默认截断到 8000 字符（max_chars 可调，上限 50000），图片只返回尺寸/类型/字节数与 OCR 文本。", "All tools are read-only: they never modify the clipboard or write/delete history. Text is truncated to 8000 characters by default (adjustable via max_chars, up to 50000); images return dimensions/MIME/byte size and OCR text only."),
    ("一键添加", "One-click setup"),
    ("已安装对应客户端时直接写入或合并配置（保留其他 MCP 服务）；配置目录不存在或现有 JSON 无法安全合并时，自动改为复制配置片段，不改动原文件。写入后请重启客户端。", "If the client is installed, writes or merges its config while preserving other MCP servers. If the config directory is missing or the existing JSON cannot be merged safely, copies a config snippet instead and leaves the file untouched. Restart the client after writing."),
    ("Claude Desktop", "Claude Desktop"),
    ("一键写入 claude_desktop_config.json：通过 stdio 启动 clipx.exe --mcp-stdio，无需令牌。", "Writes claude_desktop_config.json: launches clipx.exe --mcp-stdio over stdio; no token needed."),
    ("Cursor", "Cursor"),
    ("一键写入 ~/.cursor/mcp.json：Streamable HTTP + Authorization 请求头。", "Writes ~/.cursor/mcp.json: Streamable HTTP + Authorization header."),
    ("VS Code", "VS Code"),
    ("一键写入当前用户 mcp.json（servers.clipx）：Streamable HTTP + Authorization 请求头。", "Writes the user-level mcp.json (servers.clipx): Streamable HTTP + Authorization header."),
    ("Windsurf", "Windsurf"),
    ("一键写入 ~/.codeium/windsurf/mcp_config.json：serverUrl + Authorization 请求头。", "Writes ~/.codeium/windsurf/mcp_config.json: serverUrl + Authorization header."),
    ("Claude Code", "Claude Code"),
    ("复制 claude mcp add 命令到剪贴板；粘贴到终端执行即可接入。", "Copies the claude mcp add command to the clipboard; paste it into a terminal to connect."),
    ("复制 HTTP 配置", "Copy HTTP config"),
    ("复制通用 Streamable HTTP JSON 配置（url + Authorization 请求头）。", "Copies a generic Streamable HTTP JSON config (url + Authorization header)."),
    ("复制 stdio 配置", "Copy stdio config"),
    ("复制通用 stdio JSON 配置（command 为当前 clipx.exe，args 为 --mcp-stdio）。", "Copies a generic stdio JSON config (command points to this clipx.exe, args is --mcp-stdio)."),
    ("写入配置", "Write config"),
    ("复制命令", "Copy command"),
    ("HTTP 配置", "HTTP config"),
    ("stdio 配置", "stdio config"),
    ("MCP 服务已停用", "MCP server stopped"),
    ("MCP 服务启动失败：{err}", "Failed to start MCP server: {err}"),
    ("MCP 服务已启动：{url}（仅本机 127.0.0.1 可访问）", "MCP server started: {url} (127.0.0.1 only)"),
    ("MCP 服务端口 {port} 启动失败：{err}", "MCP server port {port} failed to start: {err}"),
    ("MCP 服务已切换端口：{url}", "MCP server switched to {url}"),
    ("MCP 服务已重启：{url}（仅本机可访问）", "MCP server restarted: {url} (local access only)"),
    ("MCP 服务重启失败：{err}", "Failed to restart MCP server: {err}"),
    ("无法定位当前 clipx 程序路径：{err}", "Cannot locate the current clipx executable: {err}"),
    ("已创建 {client} 配置：{path}。重启 {client} 后即可使用。", "Created {client} config: {path}. Restart {client} to use it."),
    ("已更新 {client} 配置：{path}。重启 {client} 后即可使用。", "Updated {client} config: {path}. Restart {client} to use it."),
    ("复制到剪贴板失败，请检查剪贴板是否被占用后重试", "Could not copy to clipboard. Make sure the clipboard is not locked by another app and try again."),
    ("已将 {client} 接入命令复制到剪贴板，粘贴到终端执行即可。", "Copied the {client} setup command to the clipboard; paste it into a terminal to run."),
    ("已将 {client} 复制到剪贴板。", "Copied {client} to the clipboard."),
    ("未检测到 {client} 配置目录（{path}），已将配置片段复制到剪贴板；安装后粘贴到对应配置文件即可。", "{client} config directory not found ({path}); copied a config snippet to the clipboard. Paste it into the client config after installing."),
    ("{client} 现有配置无法安全合并（{path}），已改为复制配置片段到剪贴板，原文件未改动。", "Existing {client} config cannot be merged safely ({path}); copied a config snippet to the clipboard instead and left the original file untouched."),
    ("无法定位用户配置目录，已将 {client} 复制到剪贴板。", "Could not locate the user config directory; copied {client} to the clipboard."),
    ("写入 {client} 配置失败：{err}", "Failed to write {client} config: {err}"),
    ("MCP 服务端口须在 1024~65535", "MCP server port must be between 1024 and 65535"),
    // ---- 托盘 ----
    ("显示 / 隐藏", "Show / Hide"),
    ("显示 / 隐藏剪贴板", "Show / Hide clipboard"),
    ("设置…", "Settings…"),
    ("退出 clipx", "Quit clipx"),
    ("退出", "Quit"),
    ("暂停采集", "Pause capture"),
    ("继续采集", "Resume capture"),
    ("再点一次确认清空", "Click again to clear"),
    ("关于 clipx", "About clipx"),
    ("新手引导", "Feature tour"),
    // ---- 托盘：修复剪贴板（clip_repair）----
    ("修复剪贴板", "Repair clipboard"),
    ("正在检查剪贴板…", "Checking clipboard…"),
    (
        "剪贴板正常：复制 / 粘贴都能用，不需要修复",
        "Clipboard is healthy: copy / paste work, no repair needed",
    ),
    (
        "已修复：结束卡死的 {} 后剪贴板恢复正常",
        "Repaired: clipboard works again after ending the stuck {}",
    ),
    (
        "剪贴板被 {}（PID {}）占着，可能它卡住了：30 秒内再点一次托盘「修复剪贴板」，将强制结束它并修复",
        "Clipboard is held by {} (PID {}), which may be stuck: click “Repair clipboard” in the tray again within 30 seconds to force it closed and repair.",
    ),
    ("正在结束占用的 {}…", "Ending the holder {}…"),
    (
        "剪贴板已经恢复正常，不需要再结束任何程序",
        "Clipboard is healthy again; nothing needs to be ended",
    ),
    ("已修复：结束 {} 后剪贴板恢复正常", "Repaired: clipboard works again after ending {}"),
    (
        "剪贴板仍被 {}（PID {}）占着；先关掉该程序再试一次",
        "Clipboard is still held by {} (PID {}); close that app and try again",
    ),
    ("强制修复失败：{}", "Force repair failed: {}"),
    (
        "占用者已变化（现在是 {}），请重新点一次「修复剪贴板」",
        "The holder changed (now {}); click “Repair clipboard” again",
    ),
    ("修复失败：{}", "Repair failed: {}"),
    (
        "当前平台不需要剪贴板修复（独占问题只出现在 Windows）",
        "No clipboard repair needed on this platform (exclusive locking is Windows-only)",
    ),
    (
        "找不到占用进程，但剪贴板仍然打不开",
        "No holder found, but the clipboard still cannot be opened",
    ),
    (
        "占用者就是 clipx 自己（请重开一次 clipx）",
        "The holder is clipx itself (please restart clipx)",
    ),
    ("打不开进程 {}：{}", "Cannot open process {}: {}"),
    ("结束进程 {} 失败：{}", "Failed to end process {}: {}"),
    (
        "已结束 {}，但剪贴板仍被占用（可能还有另一个占用者）",
        "Ended {}, but the clipboard is still held (there may be another holder)",
    ),
];

/// 新手引导（onboarding）英文词典：键是引导页里的中文原文。
const EN_ONBOARDING: &[(&str, &str)] = &[
    // 通用
    ("上一步", "Back"),
    ("下一步", "Next"),
    ("开始使用", "Get started"),
    ("跳过引导", "Skip tour"),
    ("完成", "Done"),
    ("打开设置", "Open settings"),
    ("以后可在 托盘右键 → 新手引导 重新打开本页", "You can reopen this tour anytime from the tray menu → Feature tour"),
    ("第 {} / {} 步", "Step {} of {}"),
    // 欢迎步
    ("欢迎使用 clipx", "Welcome to clipx"),
    ("一个快、轻、悦目的原生剪贴板管理器。先选好界面语言，后面每一步都能随时在设置里改。", "A fast, light, native clipboard manager. Pick your language first — everything can still be changed later in Settings."),
    ("界面语言", "Interface language"),
    ("你已成功升级到 v{v}", "You're now on v{v}"),
    ("本次更新带来输入增强五件套的逐项引导：如何触发、如何操作、如何快速试用，并可在引导内直接决定是否启用。", "This release adds a step-by-step tour of the five system enhancers: how to trigger them, how to use them and how to try them in seconds — and you can turn each one on or off right in the tour."),
    ("可以继续选择你的常用配置，也可以直接跳过。", "You can review your key preferences below, or skip right ahead."),
    ("版本亮点", "What's new"),
    ("新增「输入增强」引导：文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR 逐项讲清", "New \"Enhancers\" tour: folder quick jump, instant file search, preview pane replacement, space preview and OCR, one by one"),
    ("每项增强都能当场开关，选择即时生效并保存", "Every enhancer can be toggled on the spot; changes apply and save immediately"),
    ("界面语言：简体中文 / 繁體中文 / English，可随时切换（托盘右键 → 新手引导 可重看）", "UI languages: 简体中文 / 繁體中文 / English, switchable anytime (reopen this tour from the tray menu → Feature tour)"),
    ("输入增强五件套", "Five system enhancers"),
    ("文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR——下一步可以逐项了解、启用并试用。", "Folder quick jump, instant file search, preview pane replacement, space preview and OCR — learn, enable and try each one in the next step."),
    // 热键步
    ("选择呼出快捷键", "Pick your summon hotkey"),
    ("呼出面板的全局热键。出厂默认 Ctrl+`；它在 VS Code、终端、JetBrains 里常被占作「切换面板」，撞车就换成 Alt+`。", "The global hotkey that opens the panel. Ships with Ctrl+`; editors, terminals and IDEs often use Ctrl+` to toggle a panel, so switch to Alt+` if it clashes."),
    ("Alt + `（少冲突）", "Alt + ` (fewest clashes)"),
    ("Ctrl + `（出厂默认）", "Ctrl + ` (factory default)"),
    ("接管系统 Win+V", "Take over system Win+V"),
    ("开启后按 Win+V 会直接打开 clipx，而不是 Windows 自带的剪贴板历史。", "When on, Win+V opens clipx instead of the built-in Windows clipboard history."),
    ("当前生效：{hk}", "Active now: {hk}"),
    ("之后可在 设置 → 剪贴板 → 呼出快捷键 录制任意组合键。", "You can record any combination later in Settings → Clipboard → Summon hotkey."),
    // 粘贴步
    ("选择粘贴方式", "Choose how clipx pastes"),
    ("选中条目后 clipx 会把内容写回剪贴板并模拟按键粘贴到前台应用。", "After you pick an item, clipx writes it back to the clipboard and simulates the paste key in the foreground app."),
    ("粘贴按键", "Paste key"),
    ("Ctrl+V（通用）", "Ctrl+V (universal)"),
    ("Shift+Insert（终端更稳）", "Shift+Insert (steadier in terminals)"),
    ("双击才粘贴", "Double-click to paste"),
    ("开 = 单击只选中，双击才粘贴并关窗", "On = single click selects, double-click pastes and closes"),
    ("模拟粘贴", "Simulate paste"),
    ("写回剪贴板后自动发送粘贴键；关则只复制不粘贴", "Send the paste key after writing back; off = copy only"),
    ("粘贴后置顶", "Move to top after paste"),
    ("贴过的条目回到列表最上方", "Pasted items return to the top of the list"),
    // 功能巡礼步
    ("认识几个核心功能", "Meet the essentials"),
    ("这些是日常最常用的能力，记住快捷键就够用了。", "These are the features you'll use every day — a few shortcuts are all you need to remember."),
    ("呼出面板", "Summon the panel"),
    ("任意应用里按热键呼出面板，焦点不丢；直接打字即可用拼音/首字母模糊搜索。", "Press the hotkey in any app — focus stays put. Just type to search with fuzzy pinyin or initials."),
    ("↑↓ 选择 · Enter 粘贴 · Tab 预览 · Esc 关闭", "↑↓ select · Enter paste · Tab preview · Esc close"),
    ("按住功能键 + 方向键", "Hold modifier + arrow keys"),
    ("呼出后继续按住功能键：↑↓ 上下选择、←→ 左右翻页，松开功能键直接粘贴；连点呼出键也能循环选下一条。↑↓←→ 由面板接管，不会漏给系统（Alt+Tab、Win+其他 等系统组合仍照常生效）。", "Keep the modifier held after opening: ↑↓ moves, ←→ pages, and releasing it pastes. Tap the summon key repeatedly with the modifier held to cycle to the next item. The arrow keys are handled by the panel and never leak to the system (system chords such as Alt+Tab or Win+anything still work)."),
    ("批量队列", "Batch queue"),
    ("Alt+/ 切换 FIFO / LIFO 队列，Ctrl+Enter 按顺序一次贴完全部。", "Alt+/ toggles FIFO / LIFO queue mode; Ctrl+Enter pastes everything in order."),
    ("预览与资源管理器", "Preview & Explorer"),
    ("Word / Excel / PPT / Markdown / PDF 与图片原生预览、OCR 可搜；资源管理器里按空格快速预览。", "Native previews and searchable OCR for Word / Excel / PPT / Markdown / PDF and images; press Space in Explorer for Quick Look."),
    ("文件跳转与悬浮球", "File jump & floating ball"),
    ("文件对话框里按 Ctrl+G 直达收藏/常用目录；开启悬浮球后桌面常驻队列环，点一下即可呼出。", "Ctrl+G jumps straight to favourite folders in file dialogs; the floating ball gives you an always-on queue ring that opens the panel on click."),
    // 输入增强五件套步
    ("clipx 除了剪贴板，还内置五项系统级增强。下面逐项说明如何触发、如何操作、如何快速试用——需要哪项就打开哪项，开关立即生效。", "Beyond the clipboard, clipx ships five system-level enhancers. For each one below you'll see how to trigger it, how to use it and how to try it in seconds — turn on the ones you need; toggles apply immediately."),
    ("如何触发", "Trigger"),
    ("如何操作", "How"),
    ("快速试用", "Try it"),
    ("仅 Windows", "Windows only"),
    ("已启用", "On"),
    ("未启用", "Off"),
    ("所有开关都会即时保存，之后可在 设置 → 插件 中随时调整或查看详细选项。", "Every toggle saves instantly; you can fine-tune or read more later in Settings → Plugins."),
    ("文件夹快速跳转", "Folder quick jump"),
    ("在「打开 / 保存」对话框里，一键直达收藏或最近的文件夹。", "Jump straight to your favourite or recent folders from any Open / Save dialog."),
    ("在任意打开 / 保存对话框里按 Ctrl+G", "Press Ctrl+G in any Open / Save dialog"),
    ("输入关键字筛选 → ↑↓ 选择 → Enter 立即跳转", "Type to filter → ↑↓ to choose → Enter to jump"),
    ("打开记事本「另存为」，按 Ctrl+G 输入「桌面」回车", "Open Notepad → Save As, press Ctrl+G, type \"Desktop\" and hit Enter"),
    ("文件快搜", "Instant file search"),
    ("在资源管理器里直接打字：当前文件夹优先，再搜全盘。", "Just start typing in Explorer: the current folder first, then the whole disk."),
    ("打开资源管理器窗口，直接敲中英文、拼音或首字母", "Open an Explorer window and type letters, pinyin or initials"),
    ("↑↓ 选择 · ←→ 翻页 · Ctrl+1…9 快选 · Enter 定位 · Esc 关闭", "↑↓ select · ←→ page · Ctrl+1…9 quick pick · Enter reveal · Esc close"),
    ("随便打开一个文件夹，打两个字，按 Enter 定位文件", "Open any folder, type a few characters, press Enter to reveal the file"),
    ("预览窗格替代", "Preview pane replacement"),
    ("用 clipx 原生渲染接管资源管理器右侧预览窗格，选中即预览。", "clipx's native renderer takes over Explorer's right-hand preview pane — select a file to preview it."),
    ("开启后，在资源管理器里单击选中任意支持的文件", "Once enabled, click any supported file in Explorer"),
    ("右侧窗格即时显示图片、PDF、Office、Markdown 与代码；拖动窗口实时跟随", "The pane renders images, PDF, Office, Markdown and code instantly, and follows the window as you drag"),
    ("开启后打开一个装有文档或图片的文件夹，点选文件看右侧窗格", "Enable it, open a folder with documents or images, and click a file to watch the pane"),
    ("开启会写入当前用户的预览处理器注册（自动备份原处理器，可随时关闭恢复）。", "Enabling registers a per-user preview handler (the original handler is backed up automatically; turn it off to restore)."),
    ("Quick Look 式浮窗：资源管理器里选中文件按空格，原地看内容。", "A Quick Look-style floating window: press Space on a file in Explorer to preview it in place."),
    ("在资源管理器选中文件后按 空格", "Select a file in Explorer and press Space"),
    ("再按 空格 或 Esc 关闭；点击别处、进入编辑框自动收起", "Press Space or Esc again to close; clicking elsewhere or focusing an input dismisses it"),
    ("开启后选中一张图片或一个文档，按一下空格键", "Enable it, select an image or document, and tap Space"),
    ("OCR 图片文字识别", "OCR text recognition"),
    ("本地识别截图与图片中的文字：可搜索、可选词复制，不联网。", "Recognise text in screenshots and images locally — searchable, selectable, fully offline."),
    ("复制截图或图片（文件条目里的图片也会自动识别）", "Copy a screenshot or image (images in file entries are recognised too)"),
    ("在面板直接搜索图中文字；预览里单击选词、框选多行按阅读顺序复制", "Search the panel for words in the image; in preview, click a word or drag across lines to copy in reading order"),
    ("截一张带字的图，呼出面板搜图里的词，或在预览里选词", "Take a screenshot with text, open the panel and search a word from it — or pick words in preview"),
    // 可选插件步（行内补全 + 密码库）
    ("面板右上角调材质、布局、密度、主题色与透明度；行内补全、密码库与 MCP 服务在下一步介绍，可即时启用。", "Tune material, layout, density, accent colour and opacity in the panel's top-right menu; inline completion, vault and MCP server are introduced in the next step with instant toggles."),
    ("外观与可选增强：面板右上角调材质 / 布局 / 密度 / 主题色 / 透明度；下一步介绍行内补全、密码库与 MCP 服务三个可选插件", "Appearance & optional extras: material / layout / density / accent / opacity in the top-right menu; the next step introduces the three optional plugins — inline completion, vault and MCP server"),
    ("可选插件：行内补全与密码库", "Optional plugins: inline completion & vault"),
    ("可选插件：行内补全、密码库与 MCP 服务", "Optional plugins: inline completion, vault & MCP"),
    ("三个默认关闭的进阶能力，平时不开也不影响主剪贴板流程；未启用时不会安装或拉起任何 bw 进程，也不会监听任何 MCP 端口。下面说明如何触发、如何操作、如何快速试用——需要哪项再打开，开关立即生效。", "Three advanced capabilities that stay off by default — your everyday clipboard flow is unaffected; while disabled, no bw process is installed or launched and no MCP port is opened. For each one below you'll see how to trigger it, how to use it and how to try it in seconds — turn on what you need; toggles apply immediately."),
    ("MCP 服务（Agent 接入）", "MCP server (for agents)"),
    ("本地只读 · HTTP / stdio", "Local read-only · HTTP / stdio"),
    ("把本机剪贴板历史以 5 个只读工具开放给 Claude Desktop、Cursor、VS Code、Windsurf 等 Agent：列最近记录、全文与 OCR 搜索、读单条、看统计与来源。", "Expose local clipboard history to Claude Desktop, Cursor, VS Code, Windsurf and other agents as 5 read-only tools: list recent entries, full-text & OCR search, read one item, stats and sources."),
    ("开启后，在 设置 → MCP 服务 直接点对应客户端的一键添加，或复制 HTTP / stdio 配置片段（自动带上端点与令牌）；命令行 Agent 也可用内置 stdio 模式接入", "Once enabled, open Settings → MCP Server and click one-click add for your client, or copy the HTTP / stdio snippet (endpoint and token included automatically); CLI agents can also connect over the built-in stdio mode"),
    ("一键添加会写入或合并客户端配置并保留其他 MCP 服务；重启客户端后，直接让 AI「搜索我剪贴板里的…」即可。工具只读，不写剪贴板与数据库", "One-click add writes or merges the client config while keeping other MCP servers; restart the client and simply ask the AI to \"search my clipboard for…\". Tools are read-only and never touch the clipboard or database"),
    ("开启 MCP 服务 → 点 Claude Desktop / Cursor / VS Code / Windsurf 一键添加（未安装的客户端会改为复制配置片段），或复制 stdio JSON 片段", "Enable the MCP server → click one-click add for Claude Desktop / Cursor / VS Code / Windsurf (if the client isn't installed, a config snippet is copied instead), or copy the stdio JSON snippet"),
    ("默认关闭；仅监听 127.0.0.1 并需 Bearer 令牌，不暴露到局域网；未安装对应客户端或配置无法安全合并时只复制片段，不改动原文件。", "Off by default; listens on 127.0.0.1 only with a Bearer token and never binds to the LAN. If the client isn't installed or its config can't be merged safely, only a snippet is copied and the original file is left untouched."),
    ("去 设置 → MCP 服务 查看端点 / 一键添加 →", "Open Settings → MCP Server for endpoint / one-click add →"),
    ("更多外观在面板右上角的外观菜单：液态玻璃 / 亚克力材质、列表 / 平铺布局、三档密度、6 种主题色与透明度；行内补全、密码库与 MCP 服务在 设置 → 行内补全 / 密码库 / MCP 服务 开启。", "More looks live in the panel's top-right appearance menu: glass / acrylic material, list / grid layout, three densities, 6 accent colours and opacity; enable inline completion, vault and MCP server in Settings → Inline completion / Vault / MCP Server."),
    ("本次更新带来面向 Agent 的只读 MCP 服务：把本机剪贴板历史开放给 Claude Desktop / Cursor / VS Code / Windsurf / Claude Code，并补齐设置入口、状态展示与一键接入。下面先带你快速配置，再逐项过一遍。", "This release brings a read-only MCP server for agents: expose local clipboard history to Claude Desktop / Cursor / VS Code / Windsurf / Claude Code, complete with a settings entry, live status and one-click setup. Let's configure the essentials first, then walk through everything."),
    ("MCP 服务：设置 → MCP 服务 或托盘菜单直达；默认关闭，开启后仅监听 127.0.0.1 并需 Bearer 令牌，支持 Streamable HTTP 与 --mcp-stdio", "MCP server: open Settings → MCP Server or the tray menu; off by default, listens on 127.0.0.1 only with a Bearer token, supports Streamable HTTP and --mcp-stdio"),
    ("5 个只读工具：list_recent_clipboard / search_clipboard（全文与 OCR 深度搜索）/ get_clipboard_item / get_clipboard_stats / list_clipboard_sources；不写剪贴板与数据库", "5 read-only tools: list_recent_clipboard / search_clipboard (deep full-text & OCR search) / get_clipboard_item / get_clipboard_stats / list_clipboard_sources — never writes to the clipboard or database"),
    ("Agent 一键添加：Claude Desktop / Cursor / VS Code / Windsurf / Claude Code 一键写入或合并配置（保留其他 MCP 服务），未安装或配置异常时只复制片段不改原文件", "One-click agent setup: Claude Desktop / Cursor / VS Code / Windsurf / Claude Code write or merge configs (keeping other MCP servers); missing clients or unsafe configs get a copied snippet without touching the file"),
    ("状态与安全：服务状态、端点、请求 / 工具调用 / 会话统计、重启服务与工具清单一屏展示；令牌本机保存不在界面明文展示，复制配置不进入剪贴板历史", "Status & security: service state, endpoint, request / tool-call / session stats, restart button and tool list on one page; the token stays local and is never shown in plain text, and copied configs skip clipboard history"),
    ("只读填充 Bitwarden / Vaultwarden 的登录类条目：对接官方 bw CLI，填入账号、密码与验证码；不保存主密码，也不写回或修改密码库。", "Read-only fill for Bitwarden / Vaultwarden login items via the official bw CLI, filling username, password and codes; your master password is never stored and the vault is never modified."),
    ("先在 设置 → 密码库 启用并下载或指定 bw CLI（未启用不会安装或拉起 bw / bw serve 进程），登录并解锁后，可用面板 bw 检索或专属热键呼出；想在某应用的账号 / 密码框旁直接填，再到 设置 → 密码库 → 输入框辅助 打开「输入框内填充」（默认关闭）", "First enable it in Settings → Vault and download or point to the bw CLI (nothing is installed or launched while disabled), then sign in and unlock. Use the panel bw search or the dedicated shortcut; to fill right beside a field in another app, turn on “Fill inside input fields” in Settings → Vault → Inline field help (off by default)."),
    ("↑↓ 选择 · Enter 全填 · Alt+1/2/3 分别填账号 / 密码 / 验证码 · Esc 关闭；Windows 支持空闲超时 / 系统锁屏自动锁定", "↑↓ select · Enter fill all · Alt+1/2/3 fill username / password / code separately · Esc close; Windows supports auto-lock on idle timeout or system lock"),
    ("打开 设置 → 密码库，点「下载」自动获取 bw CLI（或手动填路径）→ 登录 → 解锁 → 需要行内填充再打开「输入框内填充」，然后到登录页点一下密码框", "Open Settings → Vault, click Download to fetch the bw CLI automatically (or enter its path) → sign in → unlock → turn on “Fill inside input fields” if you want inline fill, then click a password field on any login page"),
    ("仅支持登录类条目的只读填充（不支持新建 / 编辑 / 删除条目）；支持 Bitwarden 官方云与 Vaultwarden 自建服务器；Windows 完整支持（浏览器站点严格匹配、自动锁定），macOS 支持识别与填充。", "Read-only fill for login items only (creating / editing / deleting items is not supported); works with Bitwarden cloud and self-hosted Vaultwarden; fully supported on Windows (strict browser site matching, auto-lock), with detection and fill on macOS."),
    ("去 设置 → 密码库 启用 / 下载 / 登录 →", "Open Settings → Vault to enable / download / sign in →"),
    ("两个默认关闭的进阶能力，平时不开也不影响主剪贴板流程。下面说明如何触发、如何操作、如何快速试用——需要哪项再打开，开关立即生效。", "Two advanced capabilities that stay off by default — your everyday clipboard flow is unaffected. For each one below you'll see how to trigger it, how to use it and how to try it in seconds — turn on what you need; toggles apply immediately."),
    ("行内补全", "Inline completion"),
    ("在任意输入框打字时，光标旁提示匹配过的剪贴板内容或快捷短语。", "As you type in any input field, suggestions for matching clipboard entries or quick phrases appear beside the caret."),
    ("开启后，在任意输入框键入一段已复制文字的 3 个以上开头字符", "Once enabled, type the first 3+ characters of something you've copied in any input field"),
    ("光标旁出现候选卡：Tab 接受 · ↑↓ 选择 · Esc 关闭；匹配方式可在设置里切换", "A suggestion card appears by the caret: Tab to accept · ↑↓ to choose · Esc to dismiss; match mode is configurable in Settings"),
    ("先复制一句常用文字，启用后到记事本输入它的前 3 个字符，按 Tab 补全", "Copy a phrase you use often, enable it, type its first 3 characters in Notepad and press Tab to complete"),
    ("默认关闭；可在 设置 → 行内补全 配置排除应用、匹配方式与跟进速度。", "Off by default; configure excluded apps, match mode and follow speed in Settings → Inline completion."),
    ("密码库只读填充", "Vault read-only fill"),
    ("对接 Bitwarden / Vaultwarden 官方 CLI：登录框自动出现候选，只读填充账号、密码与验证码。", "Connects to the official Bitwarden / Vaultwarden CLI: candidates appear in login forms, filling username, password and codes read-only."),
    ("启用并登录解锁后，光标进入账号 / 密码框自动出现候选；也可在设置里配置呼出键", "Once enabled, signed in and unlocked, click into a username / password field for candidates; the summon hotkey is configurable in Settings"),
    ("↑↓ 选择 · Enter 全填 · Alt+1/2/3 分别填账号 / 密码 / 验证码 · Esc 关闭", "↑↓ select · Enter fill all · Alt+1/2/3 fill username / password / code · Esc dismiss"),
    ("启用后到 设置 → 密码库 检测并登录 bw CLI，解锁后到任一登录页点一下密码框", "Enable it, detect and sign in to the bw CLI in Settings → Vault, unlock, then click a password field on any login page"),
    ("默认关闭；主密码不落盘、只读填充不写回；需要本机已安装 Bitwarden / Vaultwarden 或 bw CLI。", "Off by default; your master password is never stored and fills are read-only; requires Bitwarden / Vaultwarden or the bw CLI installed locally."),
    ("三个插件默认关闭，不启用完全不影响日常剪贴板；所有开关都会即时保存，之后可在 设置 的对应插件页调整详细选项。", "All three plugins are off by default and never interfere with your everyday clipboard; every toggle saves instantly and can be fine-tuned later in the matching Settings page."),
    // 外观与启动步
    ("外观与启动", "Appearance & startup"),
    ("选一个顺眼的外观，并决定 clipx 如何随系统启动。", "Pick the look you like and decide how clipx starts with Windows."),
    ("外观主题", "Theme"),
    ("桌面常驻队列环，可拖动，点一下呼出剪贴板", "An always-on desktop ring; drag it anywhere, click to summon the clipboard"),
    ("登录系统后自动启动 clipx", "Start clipx automatically after you sign in"),
    ("发现新版本会提示你，点一下即可下载安装", "Prompts you when a new version is out; one click downloads and installs it"),
    // 完成步
    ("一切就绪", "You're all set"),
    ("随时按 {hk} 呼出剪贴板。所有设置都可以在设置窗口里调整，也会即时保存。", "Press {hk} anytime to open your clipboard. Everything can be tuned in Settings and saves as you go."),
    ("呼出键：{hk}", "Hotkey: {hk}"),
    ("粘贴方式：{paste}", "Paste: {paste}"),
    ("外观：{theme}", "Theme: {theme}"),
    ("悬浮球：{ball}", "Floating ball: {ball}"),
    ("输入增强：{n} / {total} 项已启用", "Enhancers: {n} of {total} enabled"),
    ("已开启", "On"),
    ("已关闭", "Off"),
];

/// 主弹窗 / 预览浮层 / 悬浮球 / 轻提示等界面（GPUI 直接渲染层）的英文词典。
/// 说明：同一原文若已在上方词条出现，这里以更新、更贴合界面的译法覆盖（后插入者生效）。
const EN_POPUP: &[(&str, &str)] = &[
    // ---- 主弹窗：通用 ----
    ("短语", "Snippet"),
    ("颜色", "Color"),
    ("链接", "Link"),
    ("代码", "Code"),
    ("没有匹配", "No matches"),
    ("剪贴板还是空的", "Clipboard is empty"),
    ("选择", "Select"),
    ("粘贴", "Paste"),
    ("空格", "Space"),
    ("预览", "Preview"),
    ("类型", "Type"),
    ("筛选", "Filter"),
    ("关于剪贴板", "About clipboard"),
    ("快捷键", "Shortcuts"),
    // ---- 快捷键速查面板（F1） ----
    (
        "Ctrl+1…9 快贴前 9 条（主键默认 Ctrl，可在设置改）",
        "Ctrl+1…9 pastes one of the first 9 items (the panel modifier is Ctrl by default, configurable)",
    ),
    (
        "↑↓ 选择 · ←→ / PgUp/Dn 翻页 · Home/End 首尾",
        "↑↓ select · ←→ / PgUp/Dn page · Home/End first & last",
    ),
    (
        "Enter 粘贴（多选连贴；队列模式贴队首） · Ctrl+Enter 换行连贴/队列全贴",
        "Enter pastes (multi-select pastes all; queue mode pastes the head) · Ctrl+Enter pastes line by line / flushes the whole queue",
    ),
    ("Shift+Enter 粘贴图片 OCR 文字", "Shift+Enter pastes OCR text of an image"),
    (
        "Tab 依次切八种类型（含代码 / 链接 / 颜色 / 短语）· 主键+Tab 仅看短语",
        "Tab walks all eight types (incl. Code / Link / Color / Snippet) · modifier+Tab snippets only",
    ),
    ("a-z 拼音搜索 · Space/中键 预览", "a-z pinyin search · Space / middle-click previews"),
    (
        "Shift+↑↓ / Shift+单击 连选 · Ctrl+单击 加减",
        "Shift+↑↓ / Shift+click extends · Ctrl+click toggles",
    ),
    (
        "Del×2 删除 · Alt/按住呼出键+单击 入队",
        "Del×2 deletes · Alt / hold the hotkey + click queues",
    ),
    ("Esc 关菜单/预览/搜索/面板", "Esc closes menu / preview / search / panel"),
    ("清除未固定", "Clear unpinned"),
    ("普通", "Normal"),
    // ---- 外观面板 ----
    ("本机", "This device"),
    ("主题色", "Accent color"),
    ("透明度", "Opacity"),
    ("弹窗透明度", "Popup opacity"),
    ("40% – 100%，拖动即时预览", "40% – 100%, drag for live preview"),
    (
        "主题、材质、布局和密度互相独立，可自由组合；主题色默认青绿 #139493。",
        "Theme, material, layout and density are independent and freely combinable; the default accent is teal #139493.",
    ),
    ("青绿", "Teal"),
    ("雾蓝", "Mist blue"),
    ("靛紫", "Indigo"),
    ("玫红", "Rose"),
    ("琥珀", "Amber"),
    ("翠绿", "Emerald"),
    // ---- 编辑浮层 / 操作 ----
    ("编辑文本", "Edit text"),
    ("Ctrl+Enter 保存", "Ctrl+Enter to save"),
    ("设为短语", "Save as snippet"),
    ("Enter 保存", "Enter to save"),
    ("另存", "Save as"),
    ("打开", "Open"),
    ("路径", "Path"),
    ("改短语", "Edit snippet"),
    ("编辑", "Edit"),
    ("复制", "Copy"),
    ("取消", "Cancel"),
    ("置顶", "Pin"),
    ("取消置顶", "Unpin"),
    ("删除", "Delete"),
    ("复制到剪贴板", "Copy to clipboard"),
    ("复制账号", "Copy username"),
    ("粘贴文字（OCR）", "Paste text (OCR)"),
    ("复制文字（OCR）", "Copy text (OCR)"),
    ("作为文件粘贴", "Paste as file"),
    ("粘贴为 JSON 文件", "Paste as JSON file"),
    ("图片另存为", "Save image as"),
    ("复制路径", "Copy path"),
    ("打开文件", "Open file"),
    ("在文件管理器中定位", "Show in file manager"),
    ("修改快捷短语", "Edit snippet"),
    ("设为快捷短语", "Save as snippet"),
    ("批量粘贴", "Paste all"),
    ("只看来自", "Only from"),
    // ---- 预览 ----
    ("第 {} 页 / 共 {} 页", "Page {} of {}"),
    ("第 {} 页", "Page {}"),
    ("第 {} / {} 页", "Page {} of {}"),
    ("正在后台加载…", "Loading in background…"),
    ("‹ 上一页", "‹ Prev"),
    ("下一页 ›", "Next ›"),
    ("重试", "Retry"),
    ("PDF 页面渲染失败", "Failed to render PDF page"),
    ("PDF 页面不可用", "PDF page unavailable"),
    ("工作簿没有可显示的工作表", "This workbook has no displayable sheet"),
    ("资源管理器预览", "Explorer preview"),
    ("空格快速预览 · Esc 关闭", "Space quick preview · Esc to close"),
    ("条目", "Item"),
    ("Esc 关闭", "Esc to close"),
    ("复制选区", "Copy selection"),
    ("复制文字", "Copy text"),
    ("图片", "Image"),
    ("文件", "File"),
    ("富文本", "Rich text"),
    ("文本", "Text"),
    ("Word 文档", "Word document"),
    ("PDF 文档", "PDF document"),
    ("Excel 表格", "Excel spreadsheet"),
    // ---- 列表副标题 / 相对时间 / 筛选标签 ----
    ("已置顶", "Pinned"),
    ("正文命中", "Matched in content"),
    ("{} 个文件", "{} files"),
    ("刚刚", "Just now"),
    ("{} 分钟前", "{} min ago"),
    ("{} 小时前", "{} h ago"),
    ("来源", "Source"),
    ("大小 {size_text}", "Size {size_text}"),
    ("第 {page}/{pages} 页 · {sel}/{total}", "Page {page}/{pages} · {sel}/{total}"),
    // ---- 其他 ----
    ("二维码", "QR code"),
    ("另有 {} 个二维码", "+{} more QR codes"),
    ("拉取标题与概述中…", "Fetching title & summary…"),
    ("复制链接", "Copy link"),
    ("现在", "Now"),
    // ---- 悬浮球 / 队列环 ----
    ("即将粘贴", "Paste now"),
    ("下一个", "Next"),
    ("共 {} 条", "{} items"),
    ("{} 项待粘贴", "{} queued"),
    ("暂无记录", "Nothing here yet"),
    ("队列为空", "Queue is empty"),
    ("{} 等 {} 个文件", "{} +{} files"),
    ("共 {} 个文件", "{} files"),
    ("普通模式", "Normal mode"),
    ("FIFO 队列", "FIFO queue"),
    ("LIFO 队列", "LIFO queue"),
    ("粘贴模式", "Paste mode"),
    ("内容预览", "Content preview"),
    ("关闭剪贴板", "Close clipboard"),
    ("打开剪贴板", "Open clipboard"),
    ("设置…", "Settings…"),
    ("双击悬浮球直接粘贴", "Double-click the ball to paste"),
    ("内容", "Content"),
    ("（空文本）", "(empty text)"),
    ("小", "Small"),
    ("标准", "Standard"),
    ("大", "Large"),
    // ---- 快速查找 / 文件夹跳转 ----
    ("全盘", "All drives"),
    ("↑↓ 选择  ·  Enter 定位  ·  Esc 关闭", "↑↓ Select  ·  Enter Locate  ·  Esc Close"),
    ("没有匹配的文件夹", "No matching folders"),
    ("取消收藏", "Remove favorite"),
    ("收藏", "Favorite"),
    ("定位中…", "Locating…"),
    ("正在定位当前文件夹…", "Locating the current folder…"),
    ("无匹配项", "No matches"),
    ("{} 项", "{} items"),
    ("{} 项（全盘）", "{} items (all drives)"),
    ("共 {} 项（当前路径 {} · 全盘 {}）", "{} items ({} in this folder · {} across all drives)"),
    // ---- 密码库弹窗 ----
    ("解锁密码库", "Unlock vault"),
    ("登录 · 二次验证", "Sign in · 2FA"),
    ("登录 Bitwarden", "Sign in to Bitwarden"),
    (
        "输入主密码解锁；关闭窗口即清空，不保存。",
        "Enter your master password to unlock. Closing the window clears it; nothing is saved.",
    ),
    (
        "账号开启了二次验证，输入验证码完成登录。",
        "Two-factor authentication is on. Enter the verification code to finish signing in.",
    ),
    (
        "主密码只进内存、永不保存；自建服务器（Vaultwarden）可在下方填地址。",
        "Your master password stays in memory only and is never saved. For a self-hosted server (Vaultwarden), enter the URL below.",
    ),
    ("账号", "Account"),
    ("邮箱", "Email"),
    ("主密码", "Master password"),
    ("自建服务器", "Self-hosted server"),
    ("收起地址", "Hide URL"),
    ("展开填地址", "Enter URL"),
    ("服务器地址", "Server URL"),
    ("验证方式", "Verification method"),
    ("验证器 App", "Authenticator app"),
    ("验证码", "Verification code"),
    ("发送验证码", "Send code"),
    ("还没登录？改为登录 →", "Not signed in? Sign in →"),
    ("请稍候…", "Please wait…"),
    ("继续", "Continue"),
    ("返回上一步", "Back"),
    ("验证", "Verify"),
    // ---- 更新与状态 / 设置 ----
    ("共 {} 项", "{} items"),
    ("状态：{}", "Status: {}"),
    ("正在获取版本信息…", "Fetching version info…"),
    (
        "检查更新失败：连不上 GitHub（网络/代理问题）",
        "Update check failed: cannot reach GitHub (network or proxy issue)",
    ),
    (
        "该平台暂无可用更新包，已为你打开下载页",
        "No update package for this platform yet; opened the download page",
    ),
    ("无法创建下载目录", "Cannot create the download folder"),
    ("正在下载 {} · {} / {}", "Downloading {} · {} / {}"),
    ("正在下载 {} · {}", "Downloading {} · {}"),
    ("正在下载 {}", "Downloading {}"),
    ("开始下载 {}", "Starting download {}"),
    ("下载失败：{reason}，请稍后重试", "Download failed: {reason}. Please try again later."),
    ("下载完成（{}），正在安装…", "Download complete ({}), installing…"),
    (
        "正在安装新版本，clipx 将自动重启…",
        "Installing the new version; clipx will restart automatically…",
    ),
    ("安装包已打开，请按提示完成更新", "Installer opened; follow its prompts to finish updating"),
    ("便携模式不自动覆盖，已打开下载页", "Portable mode does not auto-replace; opened the download page"),
    ("启动安装程序失败，已打开下载页", "Failed to launch the installer; opened the download page"),
    ("网络中断或磁盘写入被拒", "Network interrupted or disk write denied"),
    ("curl 启动失败（{e}）", "Failed to launch curl ({e})"),
    ("老版 ClipboardX 正在运行", "Legacy ClipboardX is running"),
    ("检测到老版 ClipboardX 仍设置为开机自启", "Legacy ClipboardX is still set to start with Windows"),
    ("，且仍设置为开机自启", ", and it is still set to start with Windows"),
    (
        "。历史已导入到 clipx；建议停用它的自启，避免两套剪贴板监听并存。",
        ". History has been imported into clipx; disable its autostart to avoid running two clipboard listeners.",
    ),
    ("{} 服务在运行", "{} service is running"),
    ("{} 未运行 · 自动改用内置目录递归", "{} not running · falling back to built-in folder walk"),
    ("导入文件无规则：{}", "No rules found in the import file: {}"),
    ("导入完成：新增 {added}，覆盖 {replaced}", "Import complete: {added} added, {replaced} replaced"),
    ("写盘失败：{e}", "Failed to write: {e}"),
    ("已导出 {} 条到 {}", "Exported {} rules to {}"),
    ("导出失败：{e}", "Export failed: {e}"),
    // ---- 密码库 / OCR 状态说明 ----
    (
        "未检测到 Bitwarden CLI：打开设置 → 密码库，点「下载」装内建包，或自行安装 bw 后再搜 `bw `。",
        "Bitwarden CLI not found: open Settings → Vault and click Download for the bundled copy, or install bw and search `bw `.",
    ),
    (
        "密码库已锁定：打开设置 → 密码库，点「解锁」输入主密码（记住设备开着可用 Windows Hello）。",
        "Vault is locked: open Settings → Vault, click Unlock and enter your master password (with Remember this device on, you can use Windows Hello).",
    ),
    (
        "需要二次验证：设置 → 密码库点「登录」，弹窗内可输入验证器 / 邮箱验证码完成；YubiKey 方式请到终端或网页完成一次。",
        "2FA required: go to Settings → Vault, click Sign in and enter an authenticator or email code in the dialog; for YubiKey, complete one sign-in in a terminal or browser first.",
    ),
    (
        "需要人机验证：请到网页端或终端完成一次登录后再回来解锁。",
        "Captcha required: complete one sign-in in the browser or terminal, then come back to unlock.",
    ),
    ("未检测到 bw（请先安装 Bitwarden CLI）", "bw not found (please install Bitwarden CLI)"),
    ("状态未知：{msg}", "Status unknown: {msg}"),
    (
        "已为 {name} 填入密码（账号未改）。请目视确认焦点仍在密码框后再继续。",
        "Filled the password for {name} (username unchanged). Visually confirm focus is still in the password field before continuing.",
    ),
    (
        "用户名已填入，密码未写入：为避免把密码发到错误位置，已停止自动填充。请点进密码框后按 Alt+2 只填密码。",
        "Username filled, password not written: autofill stopped so the password does not go to the wrong place. Click into the password field and press Alt+2 to fill only the password.",
    ),
    (
        "未识别到可用的密码框，已停止自动填充，以免把密码发到错误位置。请点进密码框后按 Alt+2 只填密码；账号框用 Alt+1。",
        "No usable password field detected; autofill stopped so the password does not go to the wrong place. Click into the password field and press Alt+2 for password only; use Alt+1 for the username field.",
    ),
    (
        "当前构建未含精度引擎（--no-default-features 应急瘦身）。",
        "This build has no high-accuracy OCR engine (lean build without default features).",
    ),
    (
        "模型下载失败：{err}。当前仍使用系统 OCR，可在下方重试下载。",
        "Model download failed: {err}. Still using system OCR; you can retry the download below.",
    ),
    (
        "模型已下载，请重启 clipx 后生效；重启前仍使用系统 OCR。",
        "Model downloaded. Restart clipx to activate it; system OCR is used until then.",
    ),
    (
        "精度引擎模型未就绪，当前使用系统 OCR。下载完成后需重启 clipx 才会切换到精度引擎。",
        "High-accuracy OCR models are not ready; using system OCR. After the download completes, restart clipx to switch to the high-accuracy engine.",
    ),
    ("已下载（待重启）", "Downloaded (restart to apply)"),
    ("已下载", "Downloaded"),
    ("{cargo}（开发版，非正式发版）", "{cargo} (dev build, not an official release)"),
    // ---- 单实例提示 ----
    ("clipx 已在运行", "clipx is already running"),
    (
        "点菜单栏的 clipx 图标或按呼出热键即可使用",
        "Click the clipx icon in the menu bar or press the hotkey to use it",
    ),
    // ---- 托盘 / 轻提示（逻辑层 notify / toast） ----
    ("操作失败", "Operation failed"),
    ("正在更新", "Updating"),
    ("准备下载…", "Preparing download…"),
    ("vault 操作进行中，稍候再试", "Vault operation in progress, try again shortly"),
    ("先解锁再同步", "Unlock before syncing"),
    ("再点一次确认清空历史（快捷短语保留）", "Click again to confirm clearing history (snippets are kept)"),
    (
        "再点一次确认清理（已固定保留，快捷短语保留）",
        "Click again to confirm cleanup (pinned items and snippets are kept)",
    ),
    ("悬浮球位置保存失败", "Failed to save floating ball position"),
    (
        "主窗检索已关（设置 → 密码库 → 主窗检索）：输入框内按热键仍可贴框填充",
        "Main-window search is off (Settings → Vault → Main-window search): the hotkey still works inside input boxes for inline vault fill",
    ),
    ("队列是空的：Alt+点击 先加几条", "Queue is empty: Alt+Click a few items to add them first"),
    ("设置保存失败", "Failed to save settings"),
    (
        "菜单栏图标已隐藏：用热键呼出剪贴板，设置在窗口右上「更多」菜单里",
        "Menu bar icon hidden: use the hotkey to open the clipboard; Settings is in the More menu at the top right of the window",
    ),
    (
        "Bitwarden CLI：开始下载（约 40MB，完成后自动启用）",
        "Bitwarden CLI: starting download (~40 MB, enabled automatically when done)",
    ),
    ("打不开下载页", "Could not open the download page"),
    ("打不开项目主页", "Could not open the project page"),
    (
        "OCR 精度引擎：开始下载（完成提示重启生效）",
        "OCR high-accuracy engine: starting download (restart needed after completion)",
    ),
    (
        "Bitwarden CLI 就绪：点「登录」开始使用 `bw ` 搜索",
        "Bitwarden CLI ready: click Sign in to start using `bw ` search",
    ),
    ("未选择进程", "No process selected"),
    ("已在名单中", "Already in the list"),
    ("删除失败", "Delete failed"),
    ("剪贴板不可用", "Clipboard unavailable"),
    ("复制失败", "Copy failed"),
    (
        "检查更新失败：连不上 GitHub（网络/代理问题），稍后再试",
        "Update check failed: cannot reach GitHub (network or proxy issue). Try again later.",
    ),
    (
        "vault 提示行不可填充：按行内说明先解锁/安装 bw",
        "This vault hint cannot be filled: follow the inline instructions to unlock or install bw first",
    ),
    ("粘贴失败：剪贴板没写进去，请再试一次", "Paste failed: clipboard write did not go through. Please try again."),
    (
        "目标窗口权限更高：内容已在剪贴板，请在目标窗口按 Ctrl+V",
        "The target window runs with higher privileges: the content is on the clipboard, press Ctrl+V in the target window",
    ),
    ("没有可粘贴的内容", "Nothing to paste"),
    ("TOTP 已续拷（直接粘贴）", "TOTP copied too (pasting directly)"),
    (
        "vault 填充成功，但剪贴板恢复失败（请手动复制）",
        "Vault fill succeeded, but restoring the clipboard failed (please copy manually)",
    ),
    ("已填充密码，TOTP 已续拷（直接粘贴）", "Password filled, TOTP copied too (pasting directly)"),
    (
        "vault 操作进行中（解锁/同步中…），稍候再试",
        "Vault operation in progress (unlocking/syncing…). Try again shortly.",
    ),
    ("建议已过期：重新呼出再回车", "Suggestion expired: reopen and press Enter again"),
    (
        "自动填充成功，但剪贴板恢复失败（请手动复制）",
        "Autofill succeeded, but restoring the clipboard failed (please copy manually)",
    ),
    ("复制失败：剪贴板没写进去", "Copy failed: clipboard write did not go through"),
    ("密码已复制，15 秒后自动清除", "Password copied; it will be cleared in 15 seconds"),
    ("条目已过期：重新搜一次再试", "Entry expired: search again and retry"),
    ("剪贴板不可用：换个目标窗口再试", "Clipboard unavailable: try another target window"),
    ("该条目没有用户名（只填密码用 Alt+2）", "This entry has no username (use Alt+2 to fill the password only)"),
    ("没找到用户名框：在用户名框点一下再按 Alt+1", "Username field not found: click into the username field and press Alt+1"),
    ("当前是纯复制模式：用户名没有可粘的目标", "Copy-only mode: there is no target to paste the username into"),
    ("填充失败：用户名没写进剪贴板", "Fill failed: username was not written to the clipboard"),
    (
        "用户名已填充，但剪贴板恢复失败（请手动复制）",
        "Username filled, but restoring the clipboard failed (please copy manually)",
    ),
    ("该条目没有 TOTP", "This entry has no TOTP"),
    (
        "TOTP 已复制，15 秒后自动清除（直接粘贴）",
        "TOTP copied; it will be cleared in 15 seconds (pasting directly)",
    ),
    ("队列条目暂时无法读取，请重试", "Queue item temporarily unreadable. Please retry."),
    ("批量粘贴失败，队列已保留", "Batch paste failed; the queue is kept"),
    ("该条目没有账号名", "This entry has no account name"),
    ("账号已复制", "Account copied"),
    (
        "文件夹跳转未启用：设置 → 文件夹跳转 → 打开「启用文件夹跳转」",
        "Folder jump is off: Settings → Folder jump → turn on Enable folder jump",
    ),
    ("已复制路径", "Path copied"),
    (
        "再点一次托盘「清空历史」确认（5 秒内有效，之后自动取消）",
        "Click Clear history in the tray again to confirm (valid for 5 seconds, then cancels automatically)",
    ),
    (
        "目标窗口权限更高：候选已入剪贴板，请手动删词后 Ctrl+V",
        "The target window runs with higher privileges: the candidate is on the clipboard; delete the extra text and press Ctrl+V",
    ),
    ("队列条目暂时无法读取，请重试；队列已保留", "Queue item temporarily unreadable; the queue is kept. Please retry."),
    ("已复制，但写入历史失败", "Copied, but writing to history failed"),
    ("先选中一段文字再搜索", "Select some text before searching"),
    ("已打开搜索", "Search opened"),
    ("打开搜索失败", "Failed to open search"),
    ("打开失败：文件可能已移动或删除", "Failed to open: the file may have been moved or deleted"),
    (
        "探测失败：当前没有前台窗口（先把目标文件对话框点成前台再试）",
        "Probe failed: no foreground window (bring the target file dialog to the front and try again)",
    ),
    ("正在下载 Bitwarden CLI", "Downloading Bitwarden CLI"),
    ("已清空 {n} 条历史（快捷短语保留）", "Cleared {n} history items (snippets kept)"),
    (
        "已清理 {n} 条非固定历史（已固定保留，快捷短语保留）",
        "Cleared {n} unpinned history items (pinned items and snippets kept)",
    ),
    ("已清空队列（{n} 项）", "Queue cleared ({n} items)"),
    ("打不开数据目录：{dir}", "Cannot open data folder: {dir}"),
    ("已复制 {text}", "Copied {text}"),
    ("已是最新版本 {current}", "Already on the latest version {current}"),
    ("打不开链接：{url}", "Cannot open link: {url}"),
    (
        "发现新版本 {tag}（当前 {cur}），开始自动更新…",
        "New version {tag} found (current {cur}); starting automatic update…",
    ),
    (
        "发现新版本 {tag}（当前 {cur}）· 设置「关于」页 → 下载并安装",
        "New version {tag} found (current {cur}) · Settings → About → Download and install",
    ),
    (
        "快捷键 {} 没能注册：多半已被其他程序占用，换一个再试",
        "Shortcut {} could not be registered: another app probably uses it. Try a different one.",
    ),
    ("WPF 历史导入失败：{e}", "WPF history import failed: {e}"),
    ("已从系统剪贴板历史补回 {inserted} 条", "Restored {inserted} items from system clipboard history"),
    ("已存为 {}，正在粘贴", "Saved as {}, pasting now"),
    ("已填充 {} 的密码", "Filled the password for {}"),
    ("{done_word}，TOTP 已续拷（直接粘贴）", "{done_word}; TOTP copied too (pasting directly)"),
    ("{done_word}，TOTP 已直接键入目标框", "{done_word}; TOTP typed directly into the target field"),
    ("vault 取密码失败：{e}", "Vault password fetch failed: {e}"),
    ("已填充 {} 的用户名", "Filled the username for {}"),
    ("已逐字填充 {} 的用户名", "Typed the username for {} character by character"),
    ("vault 取 TOTP 失败：{e}", "Vault TOTP fetch failed: {e}"),
    ("已为 {} 直填（未经过剪贴板）", "Direct-filled {} without using the clipboard"),
    ("已为 {} 自动填充", "Autofilled {}"),
    ("没找到密码框：若是分步登录，先点下一步/回车，再按一次热键；否则在密码框点一下再回车（或 Alt+2 单填）", "Password field not found: for a multi-step login, click Next or press Enter, then press the shortcut again; otherwise click into the password field and press Enter (or Alt+2 to fill it alone)"),
    ("没找到密码框：在密码框点一下再回车（或 Alt+2 单填）", "Password field not found: click into the password field and press Enter (or Alt+2 to fill it alone)"),
    ("没找到用户名框：在用户名框点一下再回车（或 Alt+1 单填）", "Username field not found: click into the username field and press Enter (or Alt+1 to fill it alone)"),
    ("已中止填充：焦点不在密码框（密码未写入，剪贴板已恢复）；请在密码框点一下再试", "Fill aborted: focus is not in a password field (the password was not typed and the clipboard was restored). Click into the password field and try again"),
    ("已中止填充：焦点不在用户名框（剪贴板已恢复）；请在用户名框点一下再试", "Fill aborted: focus is not in a username field (the clipboard was restored). Click into the username field and try again"),
    ("没找到密码框：在密码框点一下再试", "Password field not found: click into the password field and try again"),
    ("自动填充失败：用户名没写进剪贴板", "Autofill failed: the username was not written to the clipboard"),
    ("自动填充失败：密码没写进剪贴板", "Autofill failed: the password was not written to the clipboard"),
    ("vault 填充失败：剪贴板没写进去", "Vault fill failed: clipboard write did not go through"),
    ("上下选择 · Enter 填充 · Esc 关闭", "↑↓ select · Enter fill · Esc close"),
    ("Enter 解锁 · Esc 关闭", "Enter unlock · Esc close"),
    ("密码库已锁定", "Vault locked"),
    ("无匹配候选", "No matching entries"),
    ("锁", "Lock"),
    ("搜", "Find"),
    ("去搜索", "Search"),
    ("已按顺序粘贴并出队 {count} 条", "Pasted {count} items in order and removed them from the queue"),
    ("已清空 {n} 条历史记录", "Cleared {n} history items"),
    ("已保存：{}", "Saved: {}"),
    ("已添加规则：{class} + {proc} 「{title}」", "Rule added: {class} + {proc} \"{title}\""),
    ("已导出 {n} 条 → {}", "Exported {n} rules → {}"),
    ("导入完成：新增 {}，跳过 {}", "Import complete: {} added, {} skipped"),
    ("导入失败：{e}", "Import failed: {e}"),
    ("正在检查更新（当前 {cur}）…", "Checking for updates (current {cur})…"),
    ("本次更新带来全局悬浮球与 FIFO / LIFO 两种特殊队列模式，并把界面语言接入每一个窗口。下面先带你快速配置，再逐项了解输入增强五件套。", "This release introduces the global floating ball and the two special queue modes (FIFO / LIFO), and brings interface language support to every window. Let's set up the essentials first, then walk through the five input enhancers."),
    ("全局悬浮球：桌面常驻队列环，单击呼出、双击直接粘贴、右键切换模式，不占任务栏也不抢焦点", "Global floating ball: an always-on-desktop queue ring — click to summon, double-click to paste directly, right-click to switch modes, without touching the taskbar or stealing focus"),
    ("FIFO / LIFO 两种特殊队列模式：Alt+/ 循环切换，Alt+点击 入队，Enter 贴一条、Ctrl+Enter 一次贴完全部", "Two special queue modes, FIFO / LIFO: Alt+/ cycles modes, Alt+Click enqueues, Enter pastes the next item, Ctrl+Enter pastes the whole queue"),
    ("全界面多语言：主弹窗、悬浮球、引导页与设置统一支持 简体中文 / 繁體中文 / English，切换即时生效", "Full interface language support: main popup, floating ball, onboarding and settings all support 简体中文 / 繁體中文 / English, applied instantly"),
    ("输入增强五件套：文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR 继续逐项说明并当场开关", "Five input enhancers: folder jump, file quick search, preview pane replacement, space preview and OCR — each explained in turn with live toggles"),
    ("全局悬浮球", "Global floating ball"),
    ("桌面常驻的队列环：单击呼出剪贴板、双击直接粘贴、右键切换队列模式与预览，不占任务栏也不抢焦点。", "An always-on-desktop queue ring: click to open the clipboard, double-click to paste directly, right-click to switch queue modes and preview — no taskbar clutter, no focus stealing."),
    ("FIFO / LIFO 批量队列", "FIFO / LIFO batch queue"),
    ("Alt+/ 循环切换普通 → LIFO → FIFO；Alt+点击 入队，Enter 贴下一条，Ctrl+Enter 一次贴完全部。", "Alt+/ cycles Normal → LIFO → FIFO; Alt+Click to enqueue, Enter pastes the next item, Ctrl+Enter pastes the whole queue."),
    ("文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR——后面可以逐项了解、启用并试用。", "Folder jump, file quick search, preview pane replacement, space preview and OCR — each covered later so you can enable and try them."),
    ("桌面常驻的队列环：不占任务栏、不抢焦点，随时掌握剪贴板状态，点一下就能呼出面板。", "An always-on-desktop queue ring: no taskbar clutter, no focus stealing — see your clipboard status at a glance and open the panel with one click."),
    ("悬浮球尺寸", "Floating ball size"),
    ("桌面常驻队列环，可拖到任意位置；单击呼出剪贴板，双击直接粘贴", "Always-on-desktop queue ring, draggable anywhere; click to open the clipboard, double-click to paste directly"),
    ("开 = 环心展示图片缩略图、文本摘要、域名或色块；关 = 只显示类型字形", "On = the ring center shows image thumbnails, text snippets, domains or color swatches; Off = type glyph only"),
    ("悬浮球怎么用", "How to use the floating ball"),
    ("开启后常驻桌面右下角，可拖到任意顺手的位置；托盘右键菜单也能随时显示或隐藏。", "Once enabled it stays at the bottom-right of the desktop and can be dragged anywhere handy; the tray right-click menu can also show or hide it at any time."),
    ("环外进度弧与右下角数字徽标实时显示队列剩余条数与下一条", "The outer arc and the corner count badge show the remaining queue count and the next item in real time"),
    ("单击呼出剪贴板 · 双击直接粘贴队首 · 右键打开菜单（普通 / FIFO / LIFO、内容预览、打开或关闭面板、设置…）", "Click to open the clipboard · Double-click to paste the queue head directly · Right-click for the menu (Normal / FIFO / LIFO, content preview, open or close panel, settings…)"),
    ("打开「显示悬浮球」，把球拖到屏幕右侧，单击呼出面板，再按 Esc 关闭", "Turn on “Show floating ball”, drag it to the right edge of your screen, click to open the panel, then press Esc to close"),
    ("悬浮球不抢焦点、不挡键盘；面板打开后方向键、数字键等由 clipx 接管，Alt+Tab、Win+其他 等系统组合仍照常生效。", "The floating ball never steals focus or blocks the keyboard; while the panel is open, arrows and number keys are handled by clipx, while system chords such as Alt+Tab or Win+anything still work as usual."),
    ("批量队列：FIFO / LIFO 两种特殊模式", "Batch queues: two special modes, FIFO & LIFO"),
    ("一次整理多条、按顺序连续粘贴。Alt+/ 循环切换 普通 → LIFO → FIFO，顶栏与悬浮球徽标实时显示剩余条数。", "Collect several items and paste them one after another in order. Alt+/ cycles Normal → LIFO → FIFO; the header and floating-ball badge show the remaining count in real time."),
    ("选一条贴一条，一次只贴当前条目。", "Pick one, paste one — only the current item is pasted."),
    ("LIFO 队列 · 后进先出", "LIFO queue · Last In, First Out"),
    ("最后加入的最先贴：连续复制几条后，从最近的一条开始往前贴。", "The most recently added item is pasted first: copy several items and paste them starting from the newest."),
    ("FIFO 队列 · 先进先出", "FIFO queue · First In, First Out"),
    ("最早加入的最先贴：按加入顺序挨个贴完，适合整理好的一组内容。", "The earliest added item is pasted first: finish a group in the exact order it was added."),
    ("队列怎么用", "How to use queues"),
    ("队列模式下 Alt+点击条目即可入队或出队；FIFO 取最早加入的一条，LIFO 取最新加入的一条，队首变化时自动预写回剪贴板。", "In queue mode, Alt+Click an item to enqueue or dequeue it; FIFO takes the earliest added item and LIFO the latest, and the next item is pre-written to the clipboard whenever the head changes."),
    ("Alt+/ 循环切换模式，或在面板顶栏点模式标签；双击条目始终直接粘贴、不入队", "Alt+/ cycles modes, or click the mode label in the panel header; double-clicking an item always pastes directly without enqueuing"),
    ("Enter 粘贴下一条并出队 · Ctrl+Enter（或 Ctrl+Shift+V）按顺序一次贴完全部 · 右键悬浮球也能切模式", "Enter pastes the next item and dequeues it · Ctrl+Enter (or Ctrl+Shift+V) pastes the whole queue in order · the floating ball's right-click menu can also switch modes"),
    ("切到 FIFO 或 LIFO，Alt+点击 3 条内容入队，看悬浮球数字徽标变化，再到目标窗口连续按 Enter", "Switch to FIFO or LIFO, Alt+Click three items to enqueue them, watch the floating-ball badge update, then press Enter repeatedly in your target window"),
    ("贴完自动回普通模式", "Return to Normal when the queue empties"),
    ("开 = 队列清空后自动回到普通模式；关 = 保持当前队列模式", "On = switch back to Normal automatically once the queue is empty; Off = keep the current queue mode"),
    ("开 = 相邻纯文本合并成一段再贴；关 = 逐条粘贴", "On = merge adjacent plain-text items into one block before pasting; Off = paste one by one"),
    ("FIFO / LIFO 时在插入点旁显示剩余条数与下一条", "While FIFO / LIFO is active, show the remaining count and next item next to the caret"),
    ("桌面常驻的队列环：不占任务栏、不抢焦点；单击呼出、双击直接粘贴、右键切换模式与预览。", "An always-on-desktop queue ring: no taskbar clutter, no focus stealing; click to open, double-click to paste directly, right-click to switch modes and preview."),
    ("单击呼出 · 双击粘贴 · 右键菜单", "Click to open · Double-click to paste · Right-click menu"),
    ("Alt+/ 循环切换普通 → LIFO → FIFO；Alt+点击入队，Enter 贴下一条，Ctrl+Enter 一次贴完全部。", "Alt+/ cycles Normal → LIFO → FIFO; Alt+Click to enqueue, Enter pastes the next item, Ctrl+Enter pastes the whole queue."),
    ("文件夹快速跳转 / 文件快搜", "Folder jump / file quick search"),
    ("文件对话框里按 Ctrl+G 直达收藏与常用目录；资源管理器里直接打字，当前文件夹优先、再搜全盘。", "Press Ctrl+G in any Open/Save dialog to jump straight to pinned and frequent folders; in Explorer just start typing — the current folder first, then the whole disk."),
    ("队列模式：{mode}", "Queue mode: {mode}"),
    ("FIFO 队列（先进先出）", "FIFO queue (First In, First Out)"),
    ("LIFO 队列（后进先出）", "LIFO queue (Last In, First Out)"),
    ("共 {} 项 · 固定 {} 项", "{} items · {} pinned"),
    ("{} 条结果", "{} results"),
    ("图片 {dims}", "Image {dims}"),
    // ---- 文件型图片条目原图丢失（源是输入法/临时目录，被清理）时的预览口径 ----
    (
        "原图片文件已不在磁盘：{path}",
        "The original image file is gone from disk: {path}",
    ),
    (
        "下面只是入库时识别出的文字，图片本身已无法预览或粘贴。",
        "What follows is only the text recognised when it was captured — the image itself can no longer be previewed or pasted.",
    ),
    ("原图已不在磁盘", "original image gone"),
    ("显示入库缩略图", "showing cached thumbnail"),
    (
        "显示入库副本",
        "showing the copy kept when it was captured",
    ),
    ("行文字", "lines of text"),
    ("正在获取网页概述…", "Fetching page summary…"),
    ("PDF 位图数据无效", "Invalid PDF bitmap data"),
    ("全部", "All"),
    // ---- v0.13.x 队列引导步改版：改为「两种特殊模式介绍 + 一键试用」 ----
    ("平时保持普通模式即可，无需任何设置；需要一次按顺序连贴多条时，再临时切到 FIFO 或 LIFO，贴完自动回到普通模式。", "Normal mode is all you need day to day — nothing to configure. When you want to paste several items in order, switch to FIFO or LIFO for a moment; it returns to Normal once the queue is done."),
    ("默认：普通模式", "Default: Normal mode"),
    ("选一条贴一条，不影响日常使用；下面两种是给「一次要贴好几条」准备的可选模式", "Day to day: pick one, paste one. The two modes below are optional, for pasting several in a row"),
    ("当前已开启：{m}", "Currently active: {m}"),
    ("FIFO · 先进先出", "FIFO · First In, First Out"),
    ("例：依次复制「姓名 / 电话 / 地址」，再按顺序连贴三次。", "e.g. copy Name / Phone / Address in turn, then paste three times in that order."),
    ("LIFO · 后进先出", "LIFO · Last In, First Out"),
    ("例：临时复制了几条地址，从最新那条开始往回贴。", "e.g. you copied a few addresses; paste from the newest one backwards."),
    ("试用中：{m} 已开启并放入 {n} 条示例。按 Enter 逐条贴、Ctrl+Enter 一次贴完；点「结束试用」回到普通模式。", "Trying {m}: {n} samples queued. Enter pastes next, Ctrl+Enter pastes all; “End trial” → Normal."),
    ("试用中：{m} 已开启（剪贴板暂无记录，无示例）。复制几条后 Alt+点击 入队试试，或点「结束试用」返回普通模式。", "Trying {m} (clipboard empty). Copy a few items and Alt+Click to enqueue, or click “End trial”."),
    ("结束试用", "End trial"),
    ("试用一下", "Try it"),
    ("正常使用完全不用管它；想一次连续贴多条时再切过来：Alt+点击条目即可入队或出队，FIFO 取最早加入的一条，LIFO 取最新加入的一条，队首变化时自动预写回剪贴板。", "You never need to touch it for everyday use. When you want to paste several items in a row, switch over: Alt+Click an item to enqueue or dequeue it; FIFO takes the earliest added item and LIFO the latest, and the next item is pre-written to the clipboard whenever the head changes."),
    ("Alt+/ 循环切换 普通 → LIFO → FIFO，或在面板顶栏点模式标签；右键悬浮球也能切模式；双击条目始终直接粘贴、不入队", "Alt+/ cycles Normal → LIFO → FIFO, or click the mode chips in the panel header; the floating ball's right-click menu switches modes too; double-clicking an item always pastes directly without enqueuing"),
    ("Enter 粘贴下一条并出队 · Ctrl+Enter（或 Ctrl+Shift+V）按顺序一次贴完全部 · 贴完（开启自动回普通时）自动回到普通模式", "Enter pastes the next item and dequeues it · Ctrl+Enter (or Ctrl+Shift+V) pastes the whole queue in order · once empty it returns to Normal automatically (when that option is on)"),
    ("点上面任一模式的「试用一下」：自动切到该模式并放入 3 条示例，到任意窗口连续按 Enter 体验；点「结束试用」或离开本步即恢复普通模式", "Click “Try it” on either mode above: clipx switches to that mode and queues 3 sample items — press Enter repeatedly in any window to try it; click “End trial” or leave this step to return to Normal mode"),
    // ---- v0.14.0 升级亮点与主面板效率巡礼（含连点轮选、粘贴小贴士、外观与插件） ----
    ("本次更新把主面板里的效率操作全部讲清：数字快贴与多选、快捷短语、右键转换、粘贴为文件、隐私与数据，以及外观与可选增强。下面先带你快速配置，再逐项过一遍。", "This release walks through every productivity feature inside the panel: number quick-paste and multi-select, snippets, right-click transforms, paste-as-file, privacy and data, plus appearance and optional add-ons. Let's set up your key preferences first, then go through them one by one."),
    ("主面板效率：主键+数字快贴、Shift/Ctrl 多选连贴、Space 预览、Ctrl+P 置顶、Del×2 删除、主键+Tab 只看短语", "Panel efficiency: modifier+number quick paste, Shift/Ctrl multi-select paste, Space preview, Ctrl+P pin, Del×2 delete, modifier+Tab snippets only"),
    ("快捷短语与右键转换：历史条目右键设为短语或编辑文本；作为文件 / JSON 粘贴；桌面与资源管理器直接粘贴文字或图片会自动落成时间戳文件", "Snippets & right-click transforms: save an item as a snippet or edit its text; paste as file / JSON; pasting text or images straight into the desktop or Explorer automatically drops a timestamped file"),
    ("隐私与数据：托盘暂停采集、退出清空历史（保留短语）、标题 / 内容关键词过滤、排除应用不触发热键、历史导出 / 导入 JSON，敏感剪贴板格式自动跳过", "Privacy & data: pause capture from the tray, clear history on exit (snippets kept), title / content keyword filters, excluded apps never trigger the hotkey, JSON history export / import, sensitive clipboard formats skipped automatically"),
    ("外观与可选增强：面板右上角调材质 / 布局 / 密度 / 主题色 / 透明度；行内补全与密码库只读填充在 设置 → 行内补全 / 密码库 开启", "Appearance & optional add-ons: tune material / layout / density / theme colour / opacity from the panel's top-right menu; inline completion and read-only vault fill live in Settings → Inline completion / Vault"),
    ("呼出后继续按住功能键：↑↓ 上下选择、←→ 左右翻页，松开功能键直接粘贴；连点呼出键也能循环选下一条。↑↓←→ 由面板接管，不会漏给系统（Alt+Tab、Win+其他 等系统组合仍照常生效）。", "Keep the modifier held after opening: ↑↓ moves, ←→ pages, and releasing it pastes. Tap the summon key repeatedly with the modifier held to cycle to the next item. The arrow keys are handled by the panel and never leak to the system (system chords such as Alt+Tab or Win+anything still work)."),
    ("按住方向键 · 连点轮选", "Hold arrows · tap to cycle"),
    ("呼出面板后不用离开手位：继续按住功能键，↑↓ 上下选择、←→ 左右翻页，松开直接粘贴当前条；也可以按住功能键连点呼出键循环选下一条。", "Your hand stays on the summon keys after the panel opens: keep the modifier held for ↑↓ selection or ←→ paging, then release to paste the current item; or keep the modifier held and tap the summon key repeatedly to cycle to the next item."),
    ("按住功能键点 ↑↓←→，或按住功能键连点呼出键（Alt+` / Ctrl+` / Win+V 均适用）", "Hold the modifier and press ↑↓←→, or hold it and tap the summon key (Alt+`, Ctrl+`, Win+V all work)"),
    ("↑↓←→ 导航或连点轮选都算选过，松开功能键直接粘贴并关窗；这四个方向键由面板接管、不漏给系统（Alt+Tab、Alt+F4、Win+其他 等系统组合仍照常放行）", "Navigating with ↑↓←→ or cycling with repeated taps both count as a pick — release the modifier to paste and close. The four arrow keys are captured by the panel and never leak to the system (system chords such as Alt+Tab, Alt+F4 or Win+anything are still passed through)"),
    ("呼出面板，按住 Alt 点几下 ↓，再松开 Alt 看它直接粘贴到当前窗口", "Open the panel, hold Alt and tap ↓ a few times, then release Alt and watch it paste straight into your window"),
    ("小贴士：富文本会按原 HTML 格式粘回 Word / 浏览器；在桌面或资源管理器直接粘贴文字 / 图片会自动落成时间戳文件（右键可随时改选「作为文件粘贴」或「粘贴为 JSON 文件」）。", "Tip: rich text pastes back in its original HTML format into Word / browsers; pasting text or images on the desktop or in Explorer automatically creates a timestamped file (right-click an item to pick “Paste as file” or “Paste as JSON file” instead)."),
    ("主面板里的效率操作", "Productivity inside the panel"),
    ("除了呼出与粘贴，这些能力都在面板里直接完成——不用进设置，也不用死记快捷键。", "Everything below works right inside the panel — no settings, no long shortcut list."),
    ("数字快贴与多选", "Number quick-paste & multi-select"),
    ("面板主键（默认 Ctrl）+数字快贴第 N 条；Shift+↑↓ / Shift·Ctrl+单击 多选，Enter 一次连贴；Alt+单击入队，中键预览。", "Modifier (Ctrl by default) + number pastes the Nth visible item; Shift+↑↓ / Shift·Ctrl+click to multi-select, Enter pastes them all; Alt+click enqueues, middle-click previews."),
    ("Ctrl+1…9 快贴当前列表第 N 条（面板主键默认 Ctrl，可在设置改）；Shift+↑↓ 或 Shift/Ctrl+单击多选，Enter 一次连贴；Alt+单击入队，中键预览。", "Ctrl+1…9 pastes the Nth item in the list (the panel modifier is Ctrl by default and configurable); Shift+↑↓ or Shift/Ctrl+click selects many, Enter pastes all; Alt+click queues, middle-click previews."),
    ("快捷短语", "Snippets"),
    ("历史条目右键「设为快捷短语」，或到 设置 → 记录与检索 管理；主键+Tab 只看短语，行内补全也会带出。", "Right-click a history item → Save as snippet, or manage them in Settings → History & search; modifier+Tab shows snippets only, and inline completion offers them too."),
    ("右键历史条目「设为快捷短语」，或到 设置 → 记录与检索 管理；主键+Tab 只看短语。", "Right-click a history item → Save as snippet, or edit in Settings → History & search; modifier+Tab shows snippets."),
    ("主键 + Tab", "Modifier + Tab"),
    ("快捷键与类型筛选", "Shortcuts & type filter"),
    ("↑↓←→ / PgUp·PgDn / Home·End 导航；Space 预览（检索中 Ctrl+Space）、Ctrl+P 置顶、Del×2 删除；Tab 循环筛选 全部 / 文本 / 代码 / 图片 / 链接 / 颜色 / 文件 / 短语。", "↑↓←→ / PgUp·PgDn / Home·End navigate; Space previews (Ctrl+Space while typing), Ctrl+P pins, Del×2 deletes; Tab cycles All / Text / Code / Image / Link / Color / File / Snippet."),
    ("方向键 / PgUp·PgDn / Home·End 导航；Space 预览、Ctrl+P 置顶、Del×2 删除；Tab 在 全部 → 文本 → 代码 → 图片 → 链接 → 颜色 → 文件 → 短语 八档间循环。", "Arrows / PgUp·PgDn / Home·End move; Space previews, Ctrl+P pins, Del×2 deletes; Tab cycles through all eight: All → Text → Code → Image → Link → Color → File → Snippet."),
    ("右键菜单与粘贴为文件", "Right-click menu & paste as file"),
    ("右键可编辑文本、OCR 粘贴 / 复制、另存图片、复制路径、只看来自；作为文件或 JSON 粘贴；桌面 / 资源管理器直接粘贴文字或图片会自动落成时间戳文件。", "Right-click to edit text, paste / copy OCR text, save an image, copy path, or show only one app; paste as a file or JSON file — and pasting text or images on the desktop / in Explorer creates a timestamped file automatically."),
    ("右键可编辑文本、OCR 粘贴、另存图片、复制路径、只看来自；可作文件 / JSON 粘贴，桌面或资源管理器直接粘贴自动落成时间戳文件。", "Right-click to edit text, paste OCR, save image, copy path or filter by app; paste as file / JSON — pasting on desktop or Explorer drops a timestamped file."),
    ("右键条目", "Right-click an item"),
    ("隐私与数据尽在掌控", "Privacy & data in your hands"),
    ("托盘一键暂停采集；退出可清空历史（保留短语）；标题 / 内容关键词过滤、排除应用（前台不触发热键）；历史导出 / 导入 JSON；敏感剪贴板格式自动跳过。", "Pause capture from the tray; clear history on exit (snippets kept); filter by title / content keywords and exclude apps from triggering the hotkey; export / import history as JSON; sensitive clipboard formats are skipped automatically."),
    ("托盘一键暂停采集；退出可清空历史；支持标题 / 内容关键词过滤、排除应用不触发热键、历史导出 / 导入 JSON；敏感格式自动跳过。", "Pause capture from tray; clear history on exit; title / content keyword filters, exclude apps from the hotkey, JSON export / import; sensitive formats skipped."),
    ("托盘右键", "Tray menu"),
    ("外观与可选增强", "Appearance & optional add-ons"),
    ("面板右上角调材质、列表 / 平铺、三档密度、6 种主题色与透明度；行内补全与 Bitwarden / Vaultwarden 密码库只读填充可在 设置 → 行内补全 / 密码库 开启。", "Tune material, list / tile layout, three densities, six accent colours and opacity from the panel's top-right menu; inline completion and read-only Bitwarden / Vaultwarden vault fill live in Settings → Inline completion / Vault."),
    ("面板右上角调材质、布局、密度、主题色与透明度；行内补全与密码库只读填充在 设置 → 行内补全 / 密码库 开启。", "Tune material, layout, density, accent & opacity from the panel's top-right menu; inline completion & vault fill: Settings → matching pages."),
    ("面板右上角", "Panel top-right"),
    ("更多细节：链接自动抓标题 / 概述 / 图标，颜色条目直接出色块，多文件逐文件切换，文档正文可拖选复制，二维码本地识别，富文本按原 HTML 格式粘回。", "More details: links fetch title / summary / icon automatically, colours show swatches, multi-file items switch file by file, document text is drag-selectable, QR codes decode locally, and rich text pastes back in its original HTML format."),
    ("更多细节：链接抓标题 / 图标 · 颜色条目出色块 · 多文件逐文件切换 · 文档正文可拖选 · 二维码本地识别 · 富文本按原 HTML 粘回。", "More: link title / icon fetch · colour swatches · multi-file switching · selectable text · local QR · original HTML rich text."),
    ("本地识别截图与图片中的文字和二维码：可搜索、可选词复制，不联网。", "Recognise text and QR codes in screenshots and images locally — searchable, selectable, fully offline."),
    ("在面板直接搜索图中文字；预览里单击选词、框选多行按阅读顺序复制，或按 Shift+Enter 把 OCR 文字贴到当前窗口", "Search the panel for words in the image; in preview, click a word or drag across lines to copy in reading order — or press Shift+Enter to paste the OCR text into the current window"),
    ("预览窗格与空格预览还支持多文件逐文件切换、文档正文拖选复制（Ctrl+C 入历史）；所有开关都会即时保存，之后可在 设置 的对应插件页随时调整或查看详细选项。", "Preview pane and Space quick look also support multi-file switching and drag-to-select document text (Ctrl+C saves it to history). Every toggle saves instantly; fine-tune or read more later on the matching plugin page in Settings."),
    ("更多外观在面板右上角的外观菜单：液态玻璃 / 亚克力材质、列表 / 平铺布局、三档密度、6 种主题色与透明度；行内补全与密码库只读填充在 设置 → 行内补全 / 密码库 开启。", "More looks live in the panel's top-right appearance menu: liquid glass / acrylic material, list / tile layout, three densities, six accent colours and opacity; inline completion and read-only vault fill live in Settings → Inline completion / Vault."),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_lang_mapping() {
        assert_eq!(lang_from_tag("zh-Hans-CN"), Lang::ZhCn);
        assert_eq!(lang_from_tag("zh-Hant-TW"), Lang::ZhTw);
        assert_eq!(lang_from_tag("zh-HK"), Lang::ZhTw);
        assert_eq!(lang_from_tag("zh_CN"), Lang::ZhCn);
        assert_eq!(lang_from_tag("en-US"), Lang::En);
        assert_eq!(lang_from_tag("ja-JP"), Lang::En);
    }

    #[test]
    fn mac_text_overrides_match_known_keys() {
        for (k, z, e) in MAC_TEXT {
            assert!(en_map().contains_key(k), "未知原文键：{k}");
            assert!(!z.is_empty() && !e.is_empty());
            for ph in ["{m}", "{n}", "{v}", "{hk}"] {
                assert_eq!(k.contains(ph), z.contains(ph), "{k}");
                assert_eq!(k.contains(ph), e.contains(ph), "{k}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_system_probes_respond() {
        assert!(crate::mac_ax::preferred_language().is_some_and(|t| !t.is_empty()));
        let _ = crate::mac_ax::system_idle_secs();
        let _ = crate::mac_ax::session_locked();
    }

    #[test]
    fn win_langid_mapping() {
        assert_eq!(lang_from_win_id(0x0804), Lang::ZhCn);
        assert_eq!(lang_from_win_id(0x0404), Lang::ZhTw);
        assert_eq!(lang_from_win_id(0x0C04), Lang::ZhTw);
        assert_eq!(lang_from_win_id(0x0409), Lang::En);
    }

    #[test]
    fn setting_resolution_and_fallbacks() {
        assert_eq!(resolve("zh-CN"), Lang::ZhCn);
        assert_eq!(resolve("zh-TW"), Lang::ZhTw);
        assert_eq!(resolve("en-US"), Lang::En);
        // 简体原样返回；英文查表；缺失条目回退中文不 panic。
        assert_eq!(tr(Lang::ZhCn, "剪贴板"), "剪贴板");
        assert_eq!(tr(Lang::En, "剪贴板"), "Clipboard");
        assert_eq!(tr(Lang::En, "不存在的键"), "不存在的键");
    }

    #[test]
    fn zh_tw_conversion_handles_words_and_chars() {
        assert_eq!(to_tw("剪贴板"), "剪貼簿");
        assert_eq!(to_tw("设置"), "設定");
        assert!(to_tw("呼出快捷键").contains("快速鍵"));
        // 繁中静态翻译缓存：同键返回同一地址（leak 有界）。
        let a = tr(Lang::ZhTw, "剪贴板");
        let b = tr(Lang::ZhTw, "剪贴板");
        assert_eq!(a, b);
        assert!(std::ptr::eq(a.as_ptr(), b.as_ptr()));
        // 纯 ASCII 不泄漏，原样返回。
        assert_eq!(tr(Lang::ZhTw, "FIFO"), "FIFO");
    }

    #[test]
    fn dynamic_strings_translate_or_fall_back() {
        let _g = crate::i18n::test_lang_lock();
        // 当前语言在单测里默认简中（不依赖 CI runner 语言）。
        assert_eq!(current(), Lang::ZhCn);
        assert_eq!(tf("任意动态文本"), "任意动态文本");
        set_lang(Lang::En);
        assert_eq!(tf("剪贴板"), "Clipboard");
        assert_eq!(tf("未收录的动态文本"), "未收录的动态文本");
        set_lang(Lang::ZhCn);
        assert_eq!(t("剪贴板"), "剪贴板");
    }

    #[test]
    fn clipboard_repair_strings_are_localized() {
        // 托盘「修复剪贴板」这一组（clip_repair + logic）必须有简/繁/英三套。
        assert_eq!(tr(Lang::En, "修复剪贴板"), "Repair clipboard");
        assert_eq!(
            tr(Lang::En, "正在检查剪贴板…"),
            "Checking clipboard…"
        );
        assert_eq!(
            tr(Lang::En, "剪贴板正常：复制 / 粘贴都能用，不需要修复"),
            "Clipboard is healthy: copy / paste work, no repair needed"
        );
        assert!(to_tw("修复剪贴板").contains("剪貼簿"));
        // 模板词条填充：{}/占位按顺序落位。
        let _g = test_lang_lock();
        set_lang(Lang::ZhCn);
        assert_eq!(f1("已修复：结束卡死的 {} 后剪贴板恢复正常", "rdpclip.exe"), "已修复：结束卡死的 rdpclip.exe 后剪贴板恢复正常");
        set_lang(Lang::En);
        assert_eq!(
            f2("剪贴板被 {}（PID {}）占着，可能它卡住了：30 秒内再点一次托盘「修复剪贴板」，将强制结束它并修复", "a.exe", 7),
            "Clipboard is held by a.exe (PID 7), which may be stuck: click “Repair clipboard” in the tray again within 30 seconds to force it closed and repair."
        );
        set_lang(Lang::ZhCn);
    }

    /// 文案回归锁：这些描述与实现不符过（PgUp·PgDn 从未在 `gesture.rs::cycle_nav` 映射、
    /// `logic.rs::cycle_filter` 只有四档、文件快搜快选是 `Ctrl+1…9` 而不是 `Ctrl+N`、
    /// 出厂热键是 `Ctrl+`` 而不是「推荐 Alt+`` 躲 Win+V」），曾被同时写进引导页、
    /// 面板快捷键速查、README 与官网。锁死它们不再回到产品文案里。
    #[test]
    fn onboarding_and_help_copy_match_implementation() {
        let sources = [
            include_str!("gpui_onboarding.rs"),
            include_str!("i18n.rs"),
            include_str!("gpui_popup.rs"),
            include_str!("explorer_quickfind.rs"),
        ];
        // 断言串本身也在这份源码里，故用拼接构造，免得断言命中自己。
        let banned = [
            ["Ctrl", "+N 快选"].concat(),
            ["PgUp·PgDn", "，或按住功能键"].concat(),
            ["Tab 筛选 ", "文本 / 代码"].concat(),
            ["Tab ", "筛选类型"].concat(),
            ["主键+", "数字快贴第 N 条"].concat(),
            ["主键+N ", "快贴当前可见序号"].concat(),
            ["呼出剪贴板面板的", "全局热键"].concat(),
        ];
        for (i, src) in sources.iter().enumerate() {
            for b in &banned {
                assert!(!src.contains(b.as_str()), "源码[{i}] 里还有与实现不符的文案：{b}");
            }
            // 「带功能键的按键全部由面板吞掉」这类绝对说法同样与
            // `keymap.rs::pass_through_combo` 的放行规则冲突。
            assert!(
                !src.contains(&["绝不", "穿透给系统"].concat())
                    && !src.contains(&["不会", "穿透给系统"].concat()),
                "源码[{i}] 仍宣称按键绝不穿透（Win+*、Alt+Tab 等系统组合是放行的）",
            );
        }
    }

    /// 面板「快捷键速查」九行必须三语齐全：漏词条时英文界面会静默回退中文。
    #[test]
    fn help_panel_lines_have_translations() {
        let lines = [
            "Ctrl+1…9 快贴前 9 条（主键默认 Ctrl，可在设置改）",
            "↑↓ 选择 · ←→ / PgUp/Dn 翻页 · Home/End 首尾",
            "Enter 粘贴（多选连贴；队列模式贴队首） · Ctrl+Enter 换行连贴/队列全贴",
            "Shift+Enter 粘贴图片 OCR 文字",
            "Tab 依次切八种类型（含代码 / 链接 / 颜色 / 短语）· 主键+Tab 仅看短语",
            "a-z 拼音搜索 · Space/中键 预览",
            "Shift+↑↓ / Shift+单击 连选 · Ctrl+单击 加减",
            "Del×2 删除 · Alt/按住呼出键+单击 入队",
            "Esc 关菜单/预览/搜索/面板",
        ];
        for line in lines {
            assert_ne!(tr(Lang::En, line), line, "缺英文：{line}");
            assert!(
                MAC_TEXT.iter().any(|(zh, _, _)| *zh == line),
                "缺 macOS 词条：{line}",
            );
        }
    }
}

/// 单测里改全局语言的用例共用的互斥锁（避免并行测试互相看到对方的语言）。
#[cfg(test)]
pub(crate) fn test_lang_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}