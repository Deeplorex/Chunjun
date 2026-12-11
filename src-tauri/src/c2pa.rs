//! 只读解析 C2PA 内容凭证清单（manifest store）。
//!
//! 只回答一个问题：清单**自述**这张图是怎么来的——来源类型、软件代理、生成方和做过的操作。
//! 不验证签名、不建立信任链、不查询远程撤销；这三件事这里都没有做，调用方必须照实说“未验证”。

use crate::model::Kind;

/// IPTC 来源类型里表示“训练算法生成的媒体”的代码；其余代码不算 AI 声明。
const AI_SOURCE_TYPES: [&str; 2] = [
    "trainedAlgorithmicMedia",
    "compositeWithTrainedAlgorithmicMedia",
];
/// 单个字符串与列表的上限，避免畸形清单撑大 IPC 载荷。
const MAX_TEXT: usize = 120;
const MAX_ITEMS: usize = 16;
/// CBOR 嵌套深度上限；正常清单不超过十来层。
const MAX_DEPTH: u32 = 24;

/// 从清单里读出的自述内容。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    /// 生成方自述：新版写 `claim_generator_info.name`，旧版写 `claim_generator`。
    pub generator: String,
    /// 各条操作里的软件代理，例如 "ChatGPT gpt-image"。
    pub agents: Vec<String>,
    /// 各条操作里的来源类型简称（IPTC digitalSourceType 的最后一段）。
    pub source_types: Vec<String>,
    /// 清单列出的操作，例如 "c2pa.created"。
    pub actions: Vec<String>,
    /// 清单里带有签名盒子。只说明签名存在，不代表有效。
    pub signed: bool,
}

impl Manifest {
    pub fn declares_ai(&self) -> bool {
        self.source_types
            .iter()
            .any(|kind| AI_SOURCE_TYPES.contains(&kind.as_str()))
    }
}

/// 读出文件里的清单自述。没有清单、容器读不出或结构损坏时返回 `None`，调用方退回“字节线索”。
pub fn read(bytes: &[u8], kind: Kind) -> Option<Manifest> {
    let store = manifest_store(bytes, kind)?;
    let (root, content, _) = next_box(&store)?;
    if root != b"jumb" {
        return None;
    }
    let (label, top) = superbox(content)?;
    if label != "c2pa" {
        return None;
    }
    parse(top)
}

/// 清单仓库的内容：每个 `jumb` 是一份清单，顶层索引（如有）记着当前生效的那一份。
fn parse(top: &[u8]) -> Option<Manifest> {
    let top = boxes(top);
    let active = top
        .iter()
        .filter(|(kind, _)| *kind == b"cbor")
        .find_map(|(_, payload)| decode(payload))
        .and_then(|index| {
            let url = index.get("active_manifest")?.text()?;
            Some(url.rsplit('/').next().unwrap_or(url))
        });
    let manifests: Vec<(String, &[u8])> = top
        .iter()
        .filter(|(kind, _)| *kind == b"jumb")
        .filter_map(|(_, payload)| superbox(payload))
        .collect();
    let current = manifests
        .iter()
        .find(|(label, _)| Some(label.as_str()) == active)
        .or_else(|| {
            manifests
                .iter()
                .find(|(label, _)| label.starts_with("urn:c2pa:"))
        })
        .or_else(|| manifests.first())?;
    let parts: Vec<(String, &[u8])> = boxes(current.1)
        .iter()
        .filter(|(kind, _)| *kind == b"jumb")
        .filter_map(|(_, payload)| superbox(payload))
        .collect();

    // 活动声明：v2 优先。
    let claims: Vec<(&str, Cbor<'_>)> = parts
        .iter()
        .filter(|(label, _)| label.starts_with("c2pa.claim"))
        .filter_map(|(label, payload)| Some((label.as_str(), cbor_of(payload)?)))
        .collect();
    let claim = claims
        .iter()
        .find(|(label, _)| *label == "c2pa.claim.v2")
        .or_else(|| claims.first())
        .map(|(_, claim)| claim)?;

    let mut result = Manifest {
        generator: claim
            .get("claim_generator_info")
            .and_then(|info| info.get("name"))
            .and_then(Cbor::text)
            .or_else(|| claim.get("claim_generator").and_then(Cbor::text))
            .map_or_else(String::new, clip),
        ..Manifest::default()
    };
    result.signed = parts.iter().any(|(label, _)| label == "c2pa.signature");

    // 当前清单里的全部操作断言。它们都归属于这份声明，逐条读出来取并集。
    for (_, payload) in parts.iter().filter(|(label, _)| label == "c2pa.assertions") {
        for (name, body) in boxes(payload)
            .iter()
            .filter(|(kind, _)| *kind == b"jumb")
            .filter_map(|(_, payload)| superbox(payload))
        {
            if !name.starts_with("c2pa.actions") {
                continue;
            }
            let Some(actions) = cbor_of(body) else {
                continue;
            };
            for action in actions.get("actions").map(Cbor::items).unwrap_or(&[]) {
                push(
                    &mut result.actions,
                    action.get("action").and_then(Cbor::text),
                );
                push(
                    &mut result.source_types,
                    action
                        .get("digitalSourceType")
                        .and_then(Cbor::text)
                        .map(short_source_type),
                );
                push(&mut result.agents, agent_of(action).as_deref());
            }
        }
    }
    Some(result)
}

fn cbor_of(payload: &[u8]) -> Option<Cbor<'_>> {
    boxes(payload)
        .iter()
        .find(|(kind, _)| *kind == b"cbor")
        .and_then(|(_, data)| decode(data))
}

/// `softwareAgent` 可以是字符串，也可以是带名称与版本的对象。
fn agent_of(action: &Cbor) -> Option<String> {
    let agent = action.get("softwareAgent")?;
    match agent {
        Cbor::Text(text) => Some(clip(text)),
        Cbor::Map(_) => {
            let name = agent.get("name").and_then(Cbor::text)?;
            Some(match agent.get("version").and_then(Cbor::text) {
                Some(version) if !version.is_empty() => clip(&format!("{name} {version}")),
                _ => clip(name),
            })
        }
        _ => None,
    }
}

fn short_source_type(uri: &str) -> &str {
    uri.rsplit('/').next().unwrap_or(uri)
}

fn clip(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

/// 去重、限量并保持出现顺序。
fn push(list: &mut Vec<String>, value: Option<&str>) {
    let Some(value) = value else { return };
    if list.len() < MAX_ITEMS && !list.iter().any(|item| item == value) {
        list.push(clip(value));
    }
}

/// 取出文件里承载清单的容器：PNG 的 `caBX` 块、JPEG 的 APP11 段、WebP 的 `C2PA` 块。
fn manifest_store(bytes: &[u8], kind: Kind) -> Option<Vec<u8>> {
    match kind {
        Kind::Png => png_store(bytes),
        Kind::Jpeg => jpeg_store(bytes),
        Kind::Webp => webp_store(bytes),
        _ => None,
    }
}

fn png_store(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut at = 8;
    while at + 12 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().ok()?) as usize;
        let start = at + 8;
        let end = start.checked_add(size)?;
        let crc = bytes.get(end..end + 4)?;
        let kind = bytes.get(at + 4..at + 8)?;
        let data = bytes.get(start..end)?;
        if kind == b"caBX" {
            // CRC 不对的块不能当清单读：内容可能在传输或改写中损坏。
            let mut checked = kind.to_vec();
            checked.extend_from_slice(data);
            return (crc32fast::hash(&checked) == u32::from_be_bytes(crc.try_into().ok()?))
                .then(|| data.to_vec());
        }
        at = end + 4;
        if kind == b"IEND" {
            break;
        }
    }
    None
}

/// JPEG 把清单放在 APP11 段里。每段先有 8 字节 JPEG XT 头（CI、实例号、序号），续段再重复
/// 清单盒子的前 8 字节。段数据第 24–28 字节是 `c2pa` 的那一段是起点，其余段凭相同的实例号接续。
fn jpeg_store(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut at = 2;
    let mut store: Option<(Vec<u8>, [u8; 2])> = None;
    while at + 4 <= bytes.len() {
        if bytes[at] != 0xFF {
            break;
        }
        let marker = bytes[at + 1];
        if marker == 0xFF {
            at += 1;
            continue;
        }
        // 进入图像数据或文件结束：清单按规范必须在图像数据之前。
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        // 无长度的独立标记（重启标记、TEM）。
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            at += 2;
            continue;
        }
        let length = u16::from_be_bytes(bytes[at + 2..at + 4].try_into().ok()?) as usize;
        let Some(length) = length.checked_sub(2) else {
            break;
        };
        let start = at + 4;
        let Some(end) = start.checked_add(length) else {
            break;
        };
        let Some(segment) = bytes.get(start..end) else {
            break;
        };
        if marker == 0xEB {
            let instance = segment
                .get(2..4)
                .and_then(|id| <[u8; 2]>::try_from(id).ok());
            let continued = match (&mut store, instance) {
                (Some((data, id)), Some(instance)) if id == &instance => {
                    data.extend_from_slice(segment.get(16..)?);
                    true
                }
                _ => false,
            };
            if !continued && segment.get(24..28) == Some(b"c2pa") {
                store = Some((segment.get(8..)?.to_vec(), instance?));
            }
        }
        at = end;
    }
    store.map(|(data, _)| data)
}

fn webp_store(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return None;
    }
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().ok()?) as usize;
        let start = at + 8;
        let Some(end) = start.checked_add(size) else {
            break;
        };
        let Some(data) = bytes.get(start..end) else {
            break;
        };
        if bytes.get(at..at + 4) == Some(b"C2PA") {
            return Some(data.to_vec());
        }
        // RIFF 块按偶数字节对齐，奇数长度后跟一个填充字节。
        at = end + (size & 1);
    }
    None
}

/// 取出开头的一个盒子：`(类型, 载荷, 盒子总长)`。越界或截断时返回 `None`。
fn next_box(data: &[u8]) -> Option<(&[u8], &[u8], usize)> {
    let mut header = 8;
    let mut size = u32::from_be_bytes(data.get(0..4)?.try_into().ok()?) as usize;
    if size == 1 {
        size = usize::try_from(u64::from_be_bytes(data.get(8..16)?.try_into().ok()?)).ok()?;
        header = 16;
    } else if size == 0 {
        size = data.len();
    }
    if size < header {
        return None;
    }
    Some((data.get(4..8)?, data.get(header..size)?, size))
}

/// 顺序取出 `(类型, 载荷)`；遇到越界或截断的盒子就停在那儿，已取出的仍可用。
fn boxes(data: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut rest = data;
    while let Some((kind, payload, used)) = next_box(rest) {
        out.push((kind, payload));
        rest = &rest[used..];
    }
    out
}

/// JUMBF 超级盒的载荷：第一个盒子是 `jumd` 描述盒，其余是内容盒。
fn superbox(payload: &[u8]) -> Option<(String, &[u8])> {
    let (kind, description, used) = next_box(payload)?;
    if kind != b"jumd" {
        return None;
    }
    let label = description_label(description)?;
    Some((label, payload.get(used..)?))
}

/// 描述盒：16 字节 UUID、1 字节 toggles，toggles 低两位为 0b11 时后面是 NUL 结尾的标签。
fn description_label(payload: &[u8]) -> Option<String> {
    let toggles = *payload.get(16)?;
    if toggles & 0x03 != 0x03 {
        return Some(String::new());
    }
    let rest = payload.get(17..)?;
    let end = rest.iter().position(|&byte| byte == 0)?;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// 清单用到的几种 CBOR 类型。整数、字节串、布尔、空值与浮点归为 `Other`。
#[derive(Debug)]
enum Cbor<'a> {
    Text(&'a str),
    Array(Vec<Cbor<'a>>),
    Map(Vec<(Cbor<'a>, Cbor<'a>)>),
    Other,
}

impl<'a> Cbor<'a> {
    fn get(&self, key: &str) -> Option<&Cbor<'a>> {
        let Self::Map(entries) = self else {
            return None;
        };
        entries
            .iter()
            .find(|(name, _)| matches!(name, Self::Text(text) if *text == key))
            .map(|(_, value)| value)
    }

    fn text(&self) -> Option<&'a str> {
        match self {
            Self::Text(text) => Some(*text),
            _ => None,
        }
    }

    fn items(&self) -> &[Cbor<'a>] {
        match self {
            Self::Array(items) => items,
            _ => &[],
        }
    }
}

fn decode(data: &[u8]) -> Option<Cbor<'_>> {
    Decoder {
        data,
        at: 0,
        depth: 0,
    }
    .item()
}

struct Decoder<'a> {
    data: &'a [u8],
    at: usize,
    depth: u32,
}

impl<'a> Decoder<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let slice = self.data.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    /// 读主类型与参数；参数为 31 表示不定长。
    fn head(&mut self) -> Option<(u8, usize)> {
        let initial = self.take(1)?[0];
        let (major, info) = (initial >> 5, initial & 31);
        let argument = match info {
            0..=23 => usize::from(info),
            24 => usize::from(self.take(1)?[0]),
            25 => usize::from(u16::from_be_bytes(self.take(2)?.try_into().ok()?)),
            26 => usize::try_from(u32::from_be_bytes(self.take(4)?.try_into().ok()?)).ok()?,
            27 => usize::try_from(u64::from_be_bytes(self.take(8)?.try_into().ok()?)).ok()?,
            _ => usize::from(info),
        };
        Some((major, argument))
    }

    fn item(&mut self) -> Option<Cbor<'a>> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let value = self.item_inner();
        self.depth -= 1;
        value
    }

    fn item_inner(&mut self) -> Option<Cbor<'a>> {
        let (major, argument) = self.head()?;
        match major {
            0 | 1 | 7 => Some(Cbor::Other),
            2 => self.skip(argument).map(|_| Cbor::Other),
            3 => {
                if argument == 31 {
                    self.fragments_end()?;
                    return Some(Cbor::Other);
                }
                std::str::from_utf8(self.take(argument)?)
                    .ok()
                    .map(Cbor::Text)
            }
            4 => self.sequence(argument, false),
            5 => self.sequence(argument, true),
            _ => self.item(),
        }
    }

    /// 定长或不定长的字节串。
    fn skip(&mut self, argument: usize) -> Option<()> {
        if argument == 31 {
            self.fragments_end()
        } else {
            self.take(argument).map(|_| ())
        }
    }

    /// 不定长的字节串或文本串由若干定长片段组成，直到 break（0xFF）。
    fn fragments_end(&mut self) -> Option<()> {
        loop {
            match self.peek()? {
                0xFF => return self.take(1).map(|_| ()),
                initial if matches!(initial >> 5, 2 | 3) => {
                    let (_, argument) = self.head()?;
                    if argument == 31 {
                        return None;
                    }
                    self.take(argument)?;
                }
                _ => return None,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.at).copied()
    }

    /// 定长或不定长的数组或映射。不按声明长度预分配，畸形长度只会读到输入耗尽。
    fn sequence(&mut self, count: usize, pairs: bool) -> Option<Cbor<'a>> {
        let indefinite = count == 31;
        let mut array = Vec::new();
        let mut map = Vec::new();
        let mut remaining = if indefinite { usize::MAX } else { count };
        while remaining > 0 {
            if indefinite && self.peek()? == 0xFF {
                self.take(1);
                break;
            }
            if pairs {
                let key = self.item()?;
                let value = self.item()?;
                map.push((key, value));
            } else {
                array.push(self.item()?);
            }
            remaining -= 1;
        }
        Some(if pairs {
            Cbor::Map(map)
        } else {
            Cbor::Array(array)
        })
    }
}

/// 其他模块的测试用的清单仓库夹具。
#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    /// 测试用的小型 CBOR 编码器，只覆盖清单会用到的那几种类型。
    #[derive(Clone)]
    enum W {
        Text(String),
        Bytes(Vec<u8>),
        Arr(Vec<W>),
        Map(Vec<(&'static str, W)>),
    }

    fn head(major: u8, argument: usize) -> Vec<u8> {
        let base = major << 5;
        match argument {
            0..=23 => vec![base | argument as u8],
            24..=0xFF => vec![base | 24, argument as u8],
            0x100..=0xFFFF => {
                let mut out = vec![base | 25];
                out.extend((argument as u16).to_be_bytes());
                out
            }
            _ => {
                let mut out = vec![base | 26];
                out.extend((argument as u32).to_be_bytes());
                out
            }
        }
    }

    fn enc(items: &[W]) -> Vec<u8> {
        fn one(item: &W, out: &mut Vec<u8>) {
            match item {
                W::Text(text) => {
                    out.extend(head(3, text.len()));
                    out.extend_from_slice(text.as_bytes());
                }
                W::Bytes(bytes) => {
                    out.extend(head(2, bytes.len()));
                    out.extend_from_slice(bytes);
                }
                W::Arr(items) => {
                    out.extend(head(4, items.len()));
                    for item in items {
                        one(item, out);
                    }
                }
                W::Map(entries) => {
                    out.extend(head(5, entries.len()));
                    for (key, value) in entries {
                        one(&W::Text((*key).into()), out);
                        one(value, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for item in items {
            one(item, &mut out);
        }
        out
    }

    fn text(value: &str) -> W {
        W::Text(value.into())
    }

    fn cbor(value: W) -> Vec<u8> {
        enc(&[value])
    }

    fn box_(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    /// C2PA 规定的盒子类型 UUID，前 4 字节就是规范里的短名。
    const STORE_UUID: [u8; 16] = [
        0x63, 0x32, 0x70, 0x61, 0x00, 0x11, 0x00, 0x10, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ];
    const INNER_UUID: [u8; 16] = [
        0x63, 0x32, 0x6d, 0x61, 0x00, 0x11, 0x00, 0x10, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ];

    /// 描述盒：UUID、toggles 0x03、NUL 结尾的标签。
    fn description(uuid: &[u8; 16], label: &str) -> Vec<u8> {
        let mut out = uuid.to_vec();
        out.push(0x03);
        out.extend_from_slice(label.as_bytes());
        out.push(0);
        out
    }

    fn superbox_with(uuid: &[u8; 16], label: &str, content: &[u8]) -> Vec<u8> {
        let mut payload = box_(b"jumd", &description(uuid, label));
        payload.extend_from_slice(content);
        box_(b"jumb", &payload)
    }

    /// 超级盒：描述盒 + 内容盒。
    fn superbox(label: &str, content: &[u8]) -> Vec<u8> {
        superbox_with(&INNER_UUID, label, content)
    }

    /// 一份操作断言：一条 `c2pa.created`（带软件代理，可带来源类型），一条 `c2pa.converted`。
    fn actions(source_type: Option<&str>) -> Vec<u8> {
        let mut created = vec![("action", text("c2pa.created"))];
        created.push((
            "softwareAgent",
            W::Map(vec![
                ("name", text("ChatGPT")),
                ("version", text("gpt-image")),
            ]),
        ));
        if let Some(source_type) = source_type {
            created.push(("digitalSourceType", text(source_type)));
        }
        cbor(W::Map(vec![(
            "actions",
            W::Arr(vec![
                W::Map(created),
                W::Map(vec![("action", text("c2pa.converted"))]),
            ]),
        )]))
    }

    /// 一份清单：断言仓库 + 声明 + 签名盒子。签名内容是占位字节，纯钧不验签。
    fn manifest(label: &str, generator: &str, source_type: Option<&str>, legacy: bool) -> Vec<u8> {
        let assertions = superbox(
            "c2pa.assertions",
            &[
                superbox("c2pa.icon", &cbor(W::Map(vec![]))),
                superbox("c2pa.actions.v2", &box_(b"cbor", &actions(source_type))),
            ]
            .concat(),
        );
        let mut entries = vec![
            (
                "instanceID",
                text("xmp:iid:6b7a3819-39d7-4a7b-8139-c2179dc2e0ad"),
            ),
            (
                "created_assertions",
                W::Arr(vec![W::Map(vec![
                    ("url", text("self#jumbf=c2pa.assertions/c2pa.actions.v2")),
                    ("hash", W::Bytes(vec![0u8; 32])),
                ])]),
            ),
            ("dc:title", text("image.png")),
            ("alg", text("sha256")),
        ];
        if legacy {
            entries.push(("claim_generator", text(generator)));
        } else {
            entries.push((
                "claim_generator_info",
                W::Map(vec![("name", text(generator))]),
            ));
        }
        let claim = if legacy {
            "c2pa.claim"
        } else {
            "c2pa.claim.v2"
        };
        let mut content = assertions;
        content.extend_from_slice(&superbox(claim, &box_(b"cbor", &cbor(W::Map(entries)))));
        content.extend_from_slice(&superbox("c2pa.signature", &[0xD2, 0x86, 0x00]));
        superbox(label, &content)
    }

    /// 一份按 OpenAI 导出文件的结构造的清单，自述由 `trainedAlgorithmicMedia` 生成。
    pub(crate) fn ai_manifest(label: &str) -> Vec<u8> {
        manifest(
            label,
            "OpenAI Media Service API",
            Some("http://cv.iptc.org/newscodes/digitalsourcetype/trainedAlgorithmicMedia"),
            false,
        )
    }

    /// 一份相机拍摄的清单，不是 AI 声明。
    pub(crate) fn camera_manifest(label: &str) -> Vec<u8> {
        manifest(
            label,
            "Camera Co",
            Some("http://cv.iptc.org/newscodes/digitalsourcetype/digitalCapture"),
            false,
        )
    }

    /// 旧版写法：`claim_generator` 是字符串，声明标签是 `c2pa.claim`，没有来源类型。
    pub(crate) fn legacy_manifest(generator: &str) -> Vec<u8> {
        manifest("urn:c2pa:old", generator, None, true)
    }

    /// 清单仓库。`index` 是顶层索引里的 active_manifest 地址；为空表示没有索引。
    pub(crate) fn store(index: &str, manifests: &[Vec<u8>]) -> Vec<u8> {
        let mut content = Vec::new();
        if !index.is_empty() {
            content = box_(
                b"cbor",
                &cbor(W::Map(vec![("active_manifest", text(index))])),
            );
        }
        for manifest in manifests {
            content.extend_from_slice(manifest);
        }
        superbox_with(&STORE_UUID, "c2pa", &content)
    }

    /// 只有一份 AI 清单的仓库，等价于 `store("", &[ai_manifest("urn:c2pa:first")])`。
    pub(crate) fn ai_store() -> Vec<u8> {
        store("", &[ai_manifest("urn:c2pa:first")])
    }

    /// 读取 `ai_store` 应得的结果。
    pub(crate) fn ai_expected() -> Manifest {
        Manifest {
            generator: "OpenAI Media Service API".into(),
            agents: vec!["ChatGPT gpt-image".into()],
            source_types: vec!["trainedAlgorithmicMedia".into()],
            actions: vec!["c2pa.created".into(), "c2pa.converted".into()],
            signed: true,
        }
    }

    /// 根标签不是 `c2pa` 的 JUMBF，不是清单仓库。
    pub(crate) fn mislabeled_store() -> Vec<u8> {
        superbox_with(&STORE_UUID, "junk", &ai_manifest("urn:c2pa:x"))
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures;
    use super::*;

    fn png_with(store: &[u8]) -> Vec<u8> {
        crate::migration::fixtures::png_with(None, None, None, Some((b"caBX", store)))
    }

    /// APP11 段：JPEG XT 头（CI、实例号、序号）+ 数据；续段重复清单盒子的前 8 字节。
    fn app11(sequence: u32, body: &[u8]) -> Vec<u8> {
        let mut payload = vec![0x4A, 0x50, 0x02, 0x11];
        payload.extend_from_slice(&sequence.to_be_bytes());
        payload.extend_from_slice(body);
        let mut out = vec![0xFF, 0xEB];
        out.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
        out.extend_from_slice(&payload);
        out
    }

    #[test]
    fn png_manifest_declaring_ai_is_read() {
        let png = png_with(&fixtures::ai_store());
        let manifest = read(&png, Kind::Png).expect("清单应可读");
        assert_eq!(manifest, fixtures::ai_expected());
        assert!(manifest.declares_ai());
    }

    #[test]
    fn jpeg_app11_segments_are_reassembled() {
        let store = fixtures::ai_store();
        let (first, rest) = store.split_at(store.len() / 3);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02];
        jpeg.extend_from_slice(&app11(1, first));
        jpeg.extend_from_slice(&app11(2, &[store[..8].to_vec(), rest.to_vec()].concat()));
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
        assert_eq!(read(&jpeg, Kind::Jpeg), Some(fixtures::ai_expected()));
    }

    #[test]
    fn webp_chunk_is_read() {
        let store = fixtures::ai_store();
        let chunk = [
            b"C2PA".to_vec(),
            (store.len() as u32).to_le_bytes().to_vec(),
            store,
        ]
        .concat();
        let webp = [
            b"RIFF".to_vec(),
            (chunk.len() as u32 + 4).to_le_bytes().to_vec(),
            b"WEBP".to_vec(),
            chunk,
        ]
        .concat();
        assert_eq!(read(&webp, Kind::Webp), Some(fixtures::ai_expected()));
    }

    #[test]
    fn camera_manifest_is_not_called_ai() {
        let png = png_with(&fixtures::store(
            "",
            &[fixtures::camera_manifest("urn:c2pa:cam")],
        ));
        let manifest = read(&png, Kind::Png).expect("清单应可读");
        assert_eq!(manifest.generator, "Camera Co");
        assert_eq!(manifest.source_types, ["digitalCapture"]);
        assert!(!manifest.declares_ai());
    }

    #[test]
    fn legacy_claim_generator_is_read() {
        let png = png_with(&fixtures::store(
            "",
            &[fixtures::legacy_manifest("c2pa-rs/0.4.0")],
        ));
        let manifest = read(&png, Kind::Png).expect("旧版清单应可读");
        assert_eq!(manifest.generator, "c2pa-rs/0.4.0");
        assert!(manifest.source_types.is_empty());
        assert!(!manifest.declares_ai());
    }

    #[test]
    fn active_manifest_named_by_the_index_wins() {
        // 索引指向第二份；它排在后面，标签也不是第一个 urn:c2pa:。
        let png = png_with(&fixtures::store(
            "self#jumbf=/c2pa/urn:c2pa:second",
            &[
                fixtures::camera_manifest("urn:c2pa:cam"),
                fixtures::ai_manifest("urn:c2pa:second"),
            ],
        ));
        let manifest = read(&png, Kind::Png).expect("清单应可读");
        assert!(manifest.declares_ai());
        assert_eq!(manifest.generator, "OpenAI Media Service API");
    }

    #[test]
    fn first_manifest_is_used_without_an_index() {
        let png = png_with(&fixtures::store(
            "",
            &[fixtures::camera_manifest("urn:c2pa:cam")],
        ));
        assert_eq!(
            read(&png, Kind::Png).map(|manifest| manifest.generator),
            Some("Camera Co".into())
        );
    }

    #[test]
    fn jumbf_that_is_not_a_c2pa_store_is_rejected() {
        assert!(read(&png_with(&fixtures::mislabeled_store()), Kind::Png).is_none());
    }

    #[test]
    fn corrupt_input_returns_none_without_panicking() {
        let store = fixtures::ai_store();
        let png = png_with(&store);
        // 任何位置截断都不能 panic。
        for cut in 0..png.len() {
            let _ = read(&png[..cut], Kind::Png);
        }
        // CRC 不对的块不能当清单：数据原样，只改校验值。
        let mut broken = png.clone();
        let crc_at = 8 + 25 + 8 + store.len();
        assert_eq!(
            &png[crc_at - store.len() - 4..crc_at - store.len()],
            b"caBX"
        );
        broken[crc_at] ^= 0x01;
        assert!(read(&broken, Kind::Png).is_none());
        // 深度嵌套的 CBOR 不能耗尽栈；声称有内容却没有也不行。
        assert!(decode(&vec![0x9F; 100_000]).is_none());
        assert!(decode(&[0x7B, 0xFF, 0xFF, 0xFF, 0xFF]).is_none());
        assert!(decode(&[0x62, 0xFF]).is_none());
        // 完全不是容器，或容器里没有清单。
        assert!(read(b"not a png at all", Kind::Png).is_none());
        assert!(read(&[0xFF, 0xD8, 0xFF, 0xD9], Kind::Jpeg).is_none());
        assert!(read(b"RIFF\0\0\0\0WEBP", Kind::Webp).is_none());
        assert!(read(b"GIF89a", Kind::Gif).is_none());
        // JPEG 段头声称的长度越界。
        assert!(read(&[0xFF, 0xD8, 0xFF, 0xEB, 0xFF, 0xFF, 0x4A], Kind::Jpeg).is_none());
    }
}
