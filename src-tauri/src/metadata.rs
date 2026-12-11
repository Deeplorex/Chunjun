use std::io::Cursor;

use exif::{In, Reader, Tag};

use crate::migration::SourceMetadata;
use crate::model::{AigcFields, C2paStatus, Evidence, Kind};

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const AIGC_NAMESPACE: &str = "http://www.tc260.org.cn/ns/AIGC/1.0/";
const PNG_XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";
/// 标准 iTXt 布局：keyword\0、压缩标志与方法、空语言标签\0、空翻译关键字\0。
const PNG_XMP_STANDARD: &[u8] = b"XML:com.adobe.xmp\0\0\0\0\0";
/// 旧版迁移写出的布局：缺少翻译关键字的结尾 \0。读取时兼容，不再写出。
const PNG_XMP_LEGACY: &[u8] = b"XML:com.adobe.xmp\0\0\0\0";
const RDF_END: &str = "</rdf:RDF>";
const RDF_NAMESPACE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

const TOOL_NAME: &str = "纯钧";

/// 纯钧留在重编码副本里的处理软件标识：名称与版本。它只说明这张图经纯钧处理过，
/// 不含任何 AIGC 表述。
pub const TOOL: &str = concat!("纯钧 ", env!("CARGO_PKG_VERSION"));

/// 纯钧只写用户自己的作者、版权与说明。AIGC 声明一律只读：
/// 不添加、不改写、不删除，也不以任何平台的名义写入。
#[derive(Debug, Clone)]
pub struct MetaEdit {
    pub policy: String,
    pub author: String,
    pub copyright: String,
    pub description: String,
    /// 重编码后的副本是否带上纯钧的处理标识。仅改元数据时不写，但已有的标识会保留。
    pub stamp: bool,
}

pub fn read_evidence(bytes: &[u8]) -> Evidence {
    let mut notes = Vec::new();
    let orientation = read_orientation(bytes);
    let software = read_software(bytes);
    let mut auxiliary = Vec::new();
    if let Some(software) = software {
        auxiliary.push(format!("Software：{software}"));
        notes.push("Software 只是辅助字段，不能单独证明图片由 AI 生成。".into());
    }
    let kind = crate::migration::sniff_kind(bytes);
    let containers = crate::migration::extract(bytes, kind);
    if containers
        .xmp
        .iter()
        .any(|packet| carries_tool_stamp(packet))
    {
        auxiliary.push(format!("处理软件：{TOOL}"));
    }
    let aigc = find_declaration_in(&containers, bytes);
    let copyright = find_text_tag(bytes, "dc:rights").unwrap_or_default();
    if aigc.as_ref().is_some_and(|fields| fields.is_empty()) {
        auxiliary.push(
            "AIGC 标识存在，但内容未能解析（可能已压缩）；纯钧原样保留，不改写、不删除。".into(),
        );
    }
    if aigc.is_none() {
        notes.push("未发现 AIGC 声明。未发现不等于非 AI，也不能当成人工创作。".into());
    }
    // `c2pa` 字节只是线索；能读出清单时才把它自述的来源读出来。自述不等于已验证：
    // 签名是否有效、是否可信、是否被撤销，这里都没有查。
    let c2pa_present = bytes.windows(4).any(|window| window == b"c2pa");
    let manifest = if c2pa_present {
        crate::c2pa::read(bytes, kind)
    } else {
        None
    };
    let mut c2pa = C2paStatus {
        remote: "未验证".into(),
        ..Default::default()
    };
    match (c2pa_present, manifest) {
        (false, _) => {
            c2pa.signature = "未发现".into();
            c2pa.trust = "未发现".into();
        }
        (true, None) => {
            notes.push(
                "检测到 c2pa 字节线索，但没有读出清单容器。本版不做签名校验，也不查询远程撤销。"
                    .into(),
            );
            c2pa.present = true;
            c2pa.signature = "未验证".into();
            c2pa.trust = "未建立".into();
        }
        (true, Some(manifest)) => {
            notes.push("已读出 C2PA 内容凭证清单。清单自述未经签名验证，也不查询远程撤销。".into());
            c2pa.present = true;
            c2pa.parsed = true;
            c2pa.signature = if manifest.signed {
                "存在，未验证".into()
            } else {
                "未发现".into()
            };
            c2pa.trust = "未建立".into();
            c2pa.declares_ai = manifest.declares_ai();
            c2pa.generator = manifest.generator;
            c2pa.agents = manifest.agents;
            c2pa.source_types = manifest.source_types;
            c2pa.actions = manifest.actions;
        }
    }
    let icc = if containers.icc_raw.is_some() || containers.icc_png_chunk.is_some() {
        "存在".into()
    } else {
        "未发现".into()
    };
    let has_text_chunks = containers
        .png_chunks
        .iter()
        .any(|chunk| matches!(&chunk[4..8], b"tEXt" | b"zTXt" | b"iTXt"));
    let has_color_chunks = containers
        .png_chunks
        .iter()
        .any(|chunk| matches!(&chunk[4..8], b"gAMA" | b"cHRM" | b"sRGB" | b"cICP"));
    let aigc_in_text_chunk = aigc_in_text_chunk(&containers);
    Evidence {
        aigc,
        auxiliary,
        c2pa,
        icc,
        orientation,
        copyright,
        notes,
        exif_fields: containers
            .exif_tiff
            .as_deref()
            .map(crate::migration::exif_field_count)
            .unwrap_or(0) as u32,
        has_xmp: !containers.xmp.is_empty(),
        has_text_chunks,
        has_color_chunks,
        aigc_in_text_chunk,
    }
}

/// AIGC 声明是否存放在 PNG 文本块里（GB 45438 附录 B.2 的 tEXt 方案）。
/// XMP 包不算：它单独迁移；文本块迁不进 JPEG 副本，导出前检查据此阻断。
fn aigc_in_text_chunk(containers: &SourceMetadata) -> bool {
    const MARKER: &[u8] = b"\"ContentProducer\"";
    containers.png_chunks.iter().any(|chunk| {
        let data = &chunk[8..];
        matches!(&chunk[4..8], b"tEXt" | b"zTXt" | b"iTXt")
            && (data.starts_with(b"AIGC\0") || data.windows(MARKER.len()).any(|w| w == MARKER))
    })
}

/// 文件里的 AIGC 声明。XMP 包优先取迁移提取器重组后的字节（GIF 子块、JPEG 扩展包在原始
/// 字节里被切成片段，直接解析会读错），其次是整个文件的原始字节（PNG 文本块、EXIF 等）。
pub(crate) fn find_declaration(bytes: &[u8], kind: Kind) -> Option<AigcFields> {
    find_declaration_in(&crate::migration::extract(bytes, kind), bytes)
}

fn find_declaration_in(containers: &SourceMetadata, bytes: &[u8]) -> Option<AigcFields> {
    containers
        .xmp
        .iter()
        .find_map(|packet| find_aigc(packet))
        .or_else(|| find_aigc(bytes))
        // 读不出字段不等于没有标识：下面这些线索按“存在、未解析”处理（字段全空），
        // 导出门禁才不会因为读不懂就放行丢弃。
        .or_else(|| unparsed_declaration(containers, bytes).then(AigcFields::default))
}

/// 未能解析的声明线索：关键字是 `AIGC` 的 PNG 文本块（压缩块读不出内容，关键字本身
/// 不压缩），以及 UTF-16 编码的 `ContentProducer`（EXIF UserComment 允许 UTF-16）。
fn unparsed_declaration(containers: &SourceMetadata, bytes: &[u8]) -> bool {
    containers.png_chunks.iter().any(|chunk| {
        matches!(&chunk[4..8], b"tEXt" | b"zTXt" | b"iTXt") && chunk[8..].starts_with(b"AIGC\0")
    }) || has_utf16_producer(bytes)
}

/// UTF-16 编码的 `ContentProducer`，小端与大端各一种。
const UTF16_PRODUCER: [&[u8]; 2] = [
    b"C\0o\0n\0t\0e\0n\0t\0P\0r\0o\0d\0u\0c\0e\0r\0",
    b"\0C\0o\0n\0t\0e\0n\0t\0\0P\0r\0o\0d\0u\0c\0e\0r",
];

pub(crate) fn has_utf16_producer(bytes: &[u8]) -> bool {
    UTF16_PRODUCER
        .iter()
        .any(|marker| bytes.windows(marker.len()).any(|window| window == *marker))
}

/// 在原容器内写入个人声明（作者/版权/说明），像素字节不变。
/// 只接受 keep 与 addGeneric；原件 XMP 不是纯钧写出的纯 dc 包时拒绝，
/// 避免改动其中的 AIGC 声明或其他未理解的字段。
pub fn apply_metadata(bytes: &[u8], kind: Kind, edit: &MetaEdit) -> Result<Vec<u8>, String> {
    if edit.policy == "keep" {
        return Ok(bytes.to_vec());
    }
    if edit.policy != "addGeneric" {
        return Err("元数据策略无效".into());
    }
    let mut author = find_text_tag(bytes, "dc:creator").unwrap_or_default();
    let mut copyright = find_text_tag(bytes, "dc:rights").unwrap_or_default();
    let mut description = find_text_tag(bytes, "dc:description").unwrap_or_default();
    // 原包若带处理标识，重写时原样带上：改作者不该让标识消失。
    let has_stamp = known_packet_stamp(bytes, kind, &author, &copyright, &description)?;
    if !edit.author.trim().is_empty() {
        author = edit.author.trim().to_string();
    }
    if !edit.copyright.trim().is_empty() {
        copyright = edit.copyright.trim().to_string();
    }
    if !edit.description.trim().is_empty() {
        description = edit.description.trim().to_string();
    }
    if author.is_empty() && copyright.is_empty() && description.is_empty() {
        return Err("作者与版权声明至少需要填写作者、版权或说明中的一项".into());
    }
    let packet = xmp_packet(&author, &copyright, &description, has_stamp || edit.stamp);
    match kind {
        Kind::Jpeg => inject_jpeg_xmp(bytes, packet.as_bytes()),
        Kind::Png => inject_png_text(bytes, packet.as_bytes()),
        _ => Err("该格式不能写入作者与版权声明，请改用 JPEG 或 PNG".into()),
    }
}

/// 原件的 XMP 必须是纯钧写出的包：只含个人声明，或另带处理标识。逐包核对，
/// 任何一份不是已知形式都拒绝改写。返回是否带处理标识。
fn ensure_known_xmp(bytes: &[u8], kind: Kind, plain: &str, stamped: &str) -> Result<bool, String> {
    let unknown = unknown_xmp;
    let mut has_stamp = false;
    if kind == Kind::Jpeg {
        let mut index = 2usize;
        while index + 4 <= bytes.len() && bytes[index] == 0xff {
            let marker = bytes[index + 1];
            if marker == 0xda || marker == 0xd9 {
                break;
            }
            let size = u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]) as usize;
            let next = index + 2 + size;
            if size < 2 || next > bytes.len() {
                return Err(unknown());
            }
            let data = &bytes[index + 4..next];
            if marker == 0xe1 && data.starts_with(XMP_HEADER) {
                has_stamp |= identify(&data[XMP_HEADER.len()..], plain, stamped)?;
            }
            index = next;
        }
    } else if kind == Kind::Png {
        let mut index = 8usize;
        while index + 12 <= bytes.len() {
            let size = u32::from_be_bytes(bytes[index..index + 4].try_into().unwrap()) as usize;
            let next = index
                .checked_add(12)
                .and_then(|value| value.checked_add(size))
                .ok_or_else(unknown)?;
            if next > bytes.len() {
                return Err(unknown());
            }
            let chunk = &bytes[index + 4..index + 8];
            let data = &bytes[index + 8..index + 8 + size];
            if matches!(chunk, b"iTXt" | b"tEXt" | b"zTXt") && data.starts_with(PNG_XMP_KEYWORD) {
                let payload = if chunk == b"iTXt" && data.starts_with(PNG_XMP_STANDARD) {
                    &data[PNG_XMP_STANDARD.len()..]
                } else if chunk == b"iTXt" && data.starts_with(PNG_XMP_LEGACY) {
                    &data[PNG_XMP_LEGACY.len()..]
                } else if chunk == b"tEXt" {
                    &data[PNG_XMP_KEYWORD.len()..]
                } else {
                    // zTXt 或头部残缺的 iTXt：不猜测内容。
                    return Err(unknown());
                };
                has_stamp |= identify(payload, plain, stamped)?;
            }
            index = next;
        }
    } else {
        // TIFF（0x02BC）、GIF（XMP 扩展块）、SVG（xpacket）与 JPEG 的 ExtendedXMP：
        // 从迁移提取器取重组后的包，逐包与已知声明比对，未知的拒绝改写。
        for packet in &crate::migration::extract(bytes, kind).xmp {
            has_stamp |= identify(packet, plain, stamped)?;
        }
    }
    Ok(has_stamp)
}

fn unknown_xmp() -> String {
    "原文件的 XMP 含纯钧之外的字段或 AIGC 声明，已拒绝改写，避免改动未选择的信息或生成合成内容标识。"
        .to_string()
}

/// 原件的 XMP 是否是纯钧写出的包，带不带处理标识都算；返回它是否带。
fn known_packet_stamp(
    bytes: &[u8],
    kind: Kind,
    author: &str,
    copyright: &str,
    description: &str,
) -> Result<bool, String> {
    ensure_known_xmp(
        bytes,
        kind,
        &xmp_packet(author, copyright, description, false),
        &xmp_packet(author, copyright, description, true),
    )
}

/// 一份 XMP 包是哪种已知形式：带处理标识、不带，或者不是纯钧写出的。
fn identify(payload: &[u8], plain: &str, stamped: &str) -> Result<bool, String> {
    if payload == stamped.as_bytes() {
        Ok(true)
    } else if payload == plain.as_bytes() {
        Ok(false)
    } else {
        Err(unknown_xmp())
    }
}

/// 纯钧写出的 XMP 包：Dublin Core 的作者、版权与说明，可带处理标识；不输出任何 AIGC 字段。
fn xmp_packet(author: &str, copyright: &str, description: &str, stamp: bool) -> String {
    let mut body = String::new();
    if !author.is_empty() {
        body.push_str(&format!(
            "<dc:creator>{text}</dc:creator>",
            text = xml_escape(author)
        ));
    }
    if !copyright.is_empty() {
        body.push_str(&format!(
            "<dc:rights>{text}</dc:rights>",
            text = xml_escape(copyright)
        ));
    }
    if !description.is_empty() {
        body.push_str(&format!(
            "<dc:description>{text}</dc:description>",
            text = xml_escape(description)
        ));
    }
    body.push_str("</rdf:Description>");
    if stamp {
        body.push_str(&tool_block(true));
    }
    format!(
        "<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><rdf:Description rdf:about=\"\">{body}{RDF_END}</x:xmpmeta><?xpacket end=\"w\"?>"
    )
}

/// 只含处理标识的 XMP 包：重编码后的副本原本没有 XMP 时写入。
pub(crate) fn tool_packet() -> String {
    xmp_packet("", "", "", true)
}

/// 处理标识本身：独立的一段 rdf:Description，只有纯钧自己的两个属性。
/// `xmp:CreatorTool` 只在原件没有时写——已有的一律不覆盖。
fn tool_block(with_creator: bool) -> String {
    let creator = if with_creator {
        format!(" xmp:CreatorTool=\"{TOOL}\"")
    } else {
        String::new()
    };
    format!(
        "<rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\"{creator} tiff:ProcessingSoftware=\"{TOOL}\"/>"
    )
}

/// 给一份已有的 XMP 包追加处理标识的结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stamped {
    /// 追加后的包：原有字节原封不动，只在 RDF 结束标签前多出纯钧的一段。
    Added(Vec<u8>),
    /// 包里已经有纯钧的标识，不必重复。
    Already,
    /// 没有写入，附原因；调用方照实说明，不为此让导出失败。
    Skipped(&'static str),
}

/// 在 XMP 包末尾追加纯钧的处理标识。只做插入，不改动、不重排任何原有内容；
/// 读不出结构或已有别家写的处理软件字段时不动它。
pub(crate) fn stamp_packet(packet: &[u8]) -> Stamped {
    let Ok(text) = std::str::from_utf8(packet) else {
        return Stamped::Skipped("XMP 包不是 UTF-8 编码");
    };
    if carries_tool_stamp(packet) {
        return Stamped::Already;
    }
    if text.contains("ProcessingSoftware") {
        return Stamped::Skipped("XMP 里已有其他软件的处理记录");
    }
    let Some(at) = text.rfind(RDF_END) else {
        return Stamped::Skipped("XMP 包结构无法识别");
    };
    if !text.contains(RDF_NAMESPACE) {
        return Stamped::Skipped("XMP 包结构无法识别");
    }
    let block = tool_block(!text.contains("CreatorTool"));
    let mut out = Vec::with_capacity(packet.len() + block.len());
    out.extend_from_slice(&packet[..at]);
    out.extend_from_slice(block.as_bytes());
    out.extend_from_slice(&packet[at..]);
    Stamped::Added(out)
}

/// 一份 XMP 包里是否有纯钧（任何版本）写下的处理标识。
fn carries_tool_stamp(packet: &[u8]) -> bool {
    std::str::from_utf8(packet)
        .is_ok_and(|text| text.contains(&format!("tiff:ProcessingSoftware=\"{} ", TOOL_NAME)))
}

/// 副本里是否读得回纯钧的处理标识。导出后用它回读验证。
pub(crate) fn has_tool_stamp(bytes: &[u8], kind: Kind) -> bool {
    crate::migration::extract(bytes, kind)
        .xmp
        .iter()
        .any(|packet| carries_tool_stamp(packet))
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn find_aigc(bytes: &[u8]) -> Option<AigcFields> {
    let text = String::from_utf8_lossy(bytes);
    if let Some(fields) = aigc_from_json(&text) {
        return Some(fields);
    }
    if let Some(fields) = aigc_from_xmp_property(&text) {
        return Some(fields);
    }
    // 逐字段元素形式（旧版纯钧写出的声明）。
    let label = xml_value(&text, "AIGC:Label");
    let producer = xml_value(&text, "AIGC:ContentProducer");
    if label.is_none() && producer.is_none() {
        return None;
    }
    Some(AigcFields {
        label: label.unwrap_or_default(),
        content_producer: producer.unwrap_or_default(),
        produce_id: xml_value(&text, "AIGC:ProduceID").unwrap_or_default(),
        reserved_code1: xml_value(&text, "AIGC:ReservedCode1").unwrap_or_default(),
        content_propagator: xml_value(&text, "AIGC:ContentPropagator").unwrap_or_default(),
        propagate_id: xml_value(&text, "AIGC:PropagateID").unwrap_or_default(),
        reserved_code2: xml_value(&text, "AIGC:ReservedCode2").unwrap_or_default(),
    })
}

/// 裸 JSON 形式：PNG `AIGC` 文本块、EXIF UserComment 等（GB 45438 附录 B）。
fn aigc_from_json(text: &str) -> Option<AigcFields> {
    let marker = text.find("\"ContentProducer\"")?;
    let start = text[..marker].rfind('{')?;
    let slice = &text[start..];
    let end = matching_brace(slice)?;
    let value: serde_json::Value = serde_json::from_str(&slice[..=end]).ok()?;
    aigc_fields_of(&value)
}

/// TC260-PG-20259A 通用方案：TC260 命名空间下一个名为 AIGC 的 XMP 属性，值是 JSON 字符串。
/// 序列化器一般把它写成 rdf:Description 的属性（JSON 的引号转义成 &quot;），少数写成子元素。
fn aigc_from_xmp_property(text: &str) -> Option<AigcFields> {
    const ATTRIBUTE: &str = ":AIGC=\"";
    let mut searched = 0;
    while let Some(found) = text[searched..].find(ATTRIBUTE) {
        let at = searched + found;
        searched = at + ATTRIBUTE.len();
        let start = at + ATTRIBUTE.len();
        let Some(end) = text[start..].find('"').map(|offset| offset + start) else {
            continue;
        };
        let Some(prefix) = xmp_prefix(text, at) else {
            continue;
        };
        if !declares_aigc_namespace(text, prefix) {
            continue;
        }
        if let Some(fields) = aigc_fields_of_json(&xml_unescape(&text[start..end])) {
            return Some(fields);
        }
    }
    const ELEMENT: &str = ":AIGC>";
    let mut searched = 0;
    while let Some(found) = text[searched..].find(ELEMENT) {
        let at = searched + found;
        searched = at + ELEMENT.len();
        if !text[..at].ends_with('<') {
            continue;
        }
        let Some(prefix) = xmp_prefix(text, at) else {
            continue;
        };
        if !declares_aigc_namespace(text, prefix) {
            continue;
        }
        let start = at + ELEMENT.len();
        let close = format!("</{prefix}:AIGC>");
        let Some(end) = text[start..].find(&close).map(|offset| offset + start) else {
            continue;
        };
        if let Some(fields) = aigc_fields_of_json(&xml_unescape(&text[start..end])) {
            return Some(fields);
        }
    }
    None
}

/// `at` 指向属性或元素名里的冒号；返回它前面的命名空间前缀。
fn xmp_prefix(text: &str, at: usize) -> Option<&str> {
    let start = text[..at]
        .char_indices()
        .rev()
        .find(|(_, ch)| !(ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-'))
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(0);
    (start < at).then(|| &text[start..at])
}

/// 只认 TC260 的 AIGC 命名空间，别的前缀里同名的属性不算声明。
fn declares_aigc_namespace(text: &str, prefix: &str) -> bool {
    text.contains(&format!("xmlns:{prefix}=\"{AIGC_NAMESPACE}\""))
        || text.contains(&format!("xmlns:{prefix}='{AIGC_NAMESPACE}'"))
}

fn aigc_fields_of_json(json: &str) -> Option<AigcFields> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    aigc_fields_of(&value)
}

/// 兼容 `{"AIGC":{…}}` 与直接的内层对象两种写法。
fn aigc_fields_of(value: &serde_json::Value) -> Option<AigcFields> {
    let object = value.get("AIGC").unwrap_or(value);
    let fields = AigcFields {
        label: json_string(object, "Label"),
        content_producer: json_string(object, "ContentProducer"),
        produce_id: json_string(object, "ProduceID"),
        reserved_code1: json_string(object, "ReservedCode1"),
        content_propagator: json_string(object, "ContentPropagator"),
        propagate_id: json_string(object, "PropagateID"),
        reserved_code2: json_string(object, "ReservedCode2"),
    };
    if fields.is_empty() {
        None
    } else {
        Some(fields)
    }
}

fn json_string(value: &serde_json::Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|item| item.as_str())
        .unwrap_or_default()
        .to_string()
}

fn matching_brace(slice: &str) -> Option<usize> {
    let mut depth = 0;
    let mut quote = false;
    let mut escape = false;
    for (index, ch) in slice.char_indices() {
        if quote {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                quote = false;
            }
            continue;
        }
        match ch {
            '"' => quote = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn xml_value(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(
        text[start..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// 解开 XMP 属性值或元素文本里的 XML 转义（含数字字符引用），供 JSON 解析。
fn xml_unescape(value: &str) -> String {
    if !value.contains('&') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let named = [
            ("&lt;", '<'),
            ("&gt;", '>'),
            ("&quot;", '"'),
            ("&apos;", '\''),
            ("&amp;", '&'),
        ]
        .into_iter()
        .find(|(entity, _)| tail.starts_with(entity));
        if let Some((entity, ch)) = named {
            out.push(ch);
            rest = &tail[entity.len()..];
            continue;
        }
        // 数字字符引用最长约 10 个字符；遇到下一个 & 或超出范围就按原样处理。
        let mut semi = None;
        for (offset, ch) in tail.char_indices().take(10) {
            if ch == '&' {
                break;
            }
            if ch == ';' {
                semi = Some(offset);
                break;
            }
        }
        let code = semi.and_then(|semi| {
            let body = &tail[1..semi];
            match body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => body
                    .strip_prefix('#')
                    .and_then(|digits| digits.parse().ok()),
            }
        });
        if let (Some(ch), Some(semi)) = (code.and_then(char::from_u32), semi) {
            out.push(ch);
            rest = &tail[semi + 1..];
        } else {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn find_text_tag(bytes: &[u8], tag: &str) -> Option<String> {
    xml_value(&String::from_utf8_lossy(bytes), tag)
}

pub(crate) fn read_orientation(bytes: &[u8]) -> u16 {
    let Ok(exif) = Reader::new().read_from_container(&mut Cursor::new(bytes)) else {
        return 1;
    };
    exif.get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| (1..=8).contains(value))
        .unwrap_or(1)
}

fn read_software(bytes: &[u8]) -> Option<String> {
    let exif = Reader::new()
        .read_from_container(&mut Cursor::new(bytes))
        .ok()?;
    let field = exif.get_field(Tag::Software, In::PRIMARY)?;
    let text = field.display_value().to_string();
    let trimmed = text.trim().trim_matches('"').to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// 重编码并写入个人声明前，对源文件执行与元数据页一致的未知 XMP 门禁：
/// 纯钧写出的包允许编辑，其余（含平台的 AIGC 声明）拒绝，防止重编码顺手改动它们。
pub(crate) fn ensure_editable_xmp(bytes: &[u8], kind: Kind) -> Result<(), String> {
    let author = find_text_tag(bytes, "dc:creator").unwrap_or_default();
    let copyright = find_text_tag(bytes, "dc:rights").unwrap_or_default();
    let description = find_text_tag(bytes, "dc:description").unwrap_or_default();
    known_packet_stamp(bytes, kind, &author, &copyright, &description).map(|_| ())
}

fn inject_jpeg_xmp(bytes: &[u8], xmp: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("不是 JPEG，无法写入声明".into());
    }
    let mut output = vec![0xFF, 0xD8];
    let mut index = 2;
    while index + 1 < bytes.len() && bytes[index] == 0xFF {
        let marker = bytes[index + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x00 || (0xD0..=0xD8).contains(&marker) {
            output.push(0xFF);
            output.push(marker);
            index += 2;
            continue;
        }
        if index + 4 > bytes.len() {
            return Err("JPEG 段损坏".into());
        }
        let length = u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]) as usize;
        let next = index + 2 + length;
        if length < 2 || next > bytes.len() {
            return Err("JPEG 段损坏".into());
        }
        let segment = &bytes[index..next];
        let is_xmp = marker == 0xE1
            && segment.len() > 4 + XMP_HEADER.len()
            && &segment[4..4 + XMP_HEADER.len()] == XMP_HEADER;
        if !is_xmp {
            output.extend_from_slice(segment);
        }
        index = next;
    }
    let payload = XMP_HEADER.len() + xmp.len();
    let segment_length = payload + 2;
    if segment_length > u16::MAX as usize {
        return Err("声明内容过长".into());
    }
    output.push(0xFF);
    output.push(0xE1);
    output.extend_from_slice(&(segment_length as u16).to_be_bytes());
    output.extend_from_slice(XMP_HEADER);
    output.extend_from_slice(xmp);
    output.extend_from_slice(&bytes[index..]);
    Ok(output)
}

fn inject_png_text(bytes: &[u8], xmp: &[u8]) -> Result<Vec<u8>, String> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if !bytes.starts_with(SIGNATURE) {
        return Err("不是 PNG，无法写入声明".into());
    }
    let mut chunks = Vec::new();
    let mut index = SIGNATURE.len();
    while index + 12 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[index..index + 4].try_into().unwrap()) as usize;
        let kind = &bytes[index + 4..index + 8];
        let next = index + 12 + length;
        if next > bytes.len() {
            return Err("PNG 块损坏".into());
        }
        let data = &bytes[index + 8..index + 8 + length];
        // 只替换纯钧自己管理的 XMP 块；`AIGC` 文本声明等其他文本块原样保留。
        let drop = matches!(kind, b"iTXt" | b"tEXt" | b"zTXt") && data.starts_with(PNG_XMP_KEYWORD);
        if kind != b"IEND" && !drop {
            chunks.push(bytes[index..next].to_vec());
        }
        if kind == b"IEND" {
            break;
        }
        index = next;
    }
    let mut text = PNG_XMP_STANDARD.to_vec();
    text.extend_from_slice(xmp);
    chunks.push(png_chunk(b"iTXt", &text));
    chunks.push(png_chunk(b"IEND", &[]));
    let mut output = SIGNATURE.to_vec();
    for chunk in chunks {
        output.extend_from_slice(&chunk);
    }
    Ok(output)
}

pub(crate) fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = Vec::with_capacity(12 + data.len());
    chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(data);
    let mut crc_data = kind.to_vec();
    crc_data.extend_from_slice(data);
    let crc = crc32fast::hash(&crc_data);
    chunk.extend_from_slice(&crc.to_be_bytes());
    chunk
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generic_edit() -> MetaEdit {
        MetaEdit {
            policy: "addGeneric".into(),
            author: "作者 & 合作方".into(),
            copyright: "版权".into(),
            description: "说明".into(),
            stamp: false,
        }
    }

    /// 一份别家写出的 XMP 包：带 AIGC 声明、其他字段和 CreatorTool。
    fn vendor_packet() -> Vec<u8> {
        let declaration = format!("<TC260:AIGC>{PLATFORM_JSON}</TC260:AIGC>");
        format!(
            "<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Vendor 9\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:TC260=\"http://www.tc260.org.cn/ns/AIGC/1.0/\" xmp:CreatorTool=\"示例相机\">{declaration}<xmp:Rating>3</xmp:Rating></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>"
        )
        .into_bytes()
    }

    /// GB 45438 附录 E 规定的字符串，内容是一份平台写入的声明。
    const PLATFORM_JSON: &str = r#"{"Label":"1","ContentProducer":"示例平台","ProduceID":"platform-produce-001","ReservedCode1":"","ContentPropagator":"示例平台","PropagateID":"platform-propagate-001","ReservedCode2":""}"#;

    /// GB 45438 附录 B.2：PNG tEXt 块，块类型标识符为 AIGC。
    fn aigc_text_chunk() -> Vec<u8> {
        let mut data = b"AIGC\0".to_vec();
        data.extend_from_slice(format!(r#"{{"AIGC":{PLATFORM_JSON}}}"#).as_bytes());
        png_chunk(b"tEXt", &data)
    }

    /// 把一个块插到 IEND 前面。
    fn png_with_chunk(base: &[u8], chunk: &[u8]) -> Vec<u8> {
        let mut bytes = base[..base.len() - 12].to_vec();
        bytes.extend_from_slice(chunk);
        bytes.extend_from_slice(&base[base.len() - 12..]);
        bytes
    }

    /// TC260-PG-20259A 通用方案：TC260 命名空间下名为 AIGC 的 XMP 属性。序列化器可以把它
    /// 写成 rdf:Description 的属性（引号转义成 &quot;），也可以写成子元素。
    fn png_with_aigc_xmp(attribute_form: bool) -> Vec<u8> {
        let head = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:TC260="http://www.tc260.org.cn/ns/AIGC/1.0/""#;
        let value = if attribute_form {
            format!(
                r#" TC260:AIGC="{}"/>"#,
                PLATFORM_JSON.replace('"', "&quot;")
            )
        } else {
            format!("<TC260:AIGC>{PLATFORM_JSON}</TC260:AIGC></rdf:Description>")
        };
        let mut data = PNG_XMP_STANDARD.to_vec();
        data.extend_from_slice(
            format!("{head}{value}</rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>").as_bytes(),
        );
        png_with_chunk(&sample_png(), &png_chunk(b"iTXt", &data))
    }

    fn assert_platform_fields(fields: &AigcFields) {
        assert_eq!(fields.label, "1");
        assert_eq!(fields.content_producer, "示例平台");
        assert_eq!(fields.produce_id, "platform-produce-001");
        assert_eq!(fields.content_propagator, "示例平台");
        assert_eq!(fields.propagate_id, "platform-propagate-001");
        assert!(fields.reserved_code1.is_empty() && fields.reserved_code2.is_empty());
    }

    #[test]
    fn standard_declaration_forms_are_detected() {
        for attribute_form in [true, false] {
            let evidence = read_evidence(&png_with_aigc_xmp(attribute_form));
            assert_platform_fields(evidence.aigc.as_ref().expect("XMP 属性形式应可读回"));
            assert!(!evidence.aigc_in_text_chunk, "XMP 包不算文本块");
        }
        let evidence = read_evidence(&png_with_chunk(&sample_png(), &aigc_text_chunk()));
        assert_platform_fields(evidence.aigc.as_ref().expect("文本块形式应可读回"));
        assert!(evidence.aigc_in_text_chunk);
        // 别的命名空间里同名的属性不是声明。
        let foreign = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:other="urn:example" other:AIGC="{&quot;Label&quot;:&quot;1&quot;}"/></rdf:RDF></x:xmpmeta><?xpacket end="w"?>"#;
        let mut data = PNG_XMP_STANDARD.to_vec();
        data.extend_from_slice(foreign.as_bytes());
        assert!(
            read_evidence(&png_with_chunk(&sample_png(), &png_chunk(b"iTXt", &data)))
                .aigc
                .is_none()
        );
    }

    #[test]
    fn unreadable_declaration_markers_count_as_present() {
        // 压缩的 AIGC 文本块：内容读不出，关键字足以说明有标识。
        let source = png_with_chunk(
            &sample_png(),
            &png_chunk(b"zTXt", b"AIGC\0\0\x78\x9c\x00\x01\x02"),
        );
        let evidence = read_evidence(&source);
        assert!(evidence.aigc.expect("读不出字段也要算存在").is_empty());
        assert!(evidence.aigc_in_text_chunk);
        assert!(evidence
            .auxiliary
            .iter()
            .any(|line| line.contains("内容未能解析")));
        assert!(!evidence
            .notes
            .iter()
            .any(|note| note.contains("未发现 AIGC")));

        // EXIF UserComment 允许 UTF-16：明文扫描找不到 ContentProducer。
        let utf16 = |encode: fn(u16) -> [u8; 2]| -> Vec<u8> {
            r#"{"AIGC":{"Label":"1","ContentProducer":"示例平台"}}"#
                .encode_utf16()
                .flat_map(encode)
                .collect()
        };
        for encode in [u16::to_le_bytes, u16::to_be_bytes] {
            let mut data = b"Comment\0".to_vec();
            data.extend(utf16(encode));
            let evidence =
                read_evidence(&png_with_chunk(&sample_png(), &png_chunk(b"tEXt", &data)));
            assert!(evidence
                .aigc
                .expect("UTF-16 的声明线索也要算存在")
                .is_empty());
        }
        // 普通文字不会被误判成声明。
        let plain = png_with_chunk(&sample_png(), &png_chunk(b"tEXt", b"Comment\0hello"));
        assert!(read_evidence(&plain).aigc.is_none());
    }

    #[test]
    fn legacy_layout_personal_declaration_is_recognized_and_rewritten_in_standard_layout() {
        // 旧版纯钧重编码时写出的 XMP 块缺少翻译关键字的结尾 \0；里面的个人声明仍要能继续编辑。
        let mut data = PNG_XMP_LEGACY.to_vec();
        data.extend_from_slice(xmp_packet("旧作者", "", "", false).as_bytes());
        let source = png_with_chunk(&sample_png(), &png_chunk(b"iTXt", &data));
        let edit = MetaEdit {
            policy: "addGeneric".into(),
            author: "新作者".into(),
            ..generic_edit()
        };
        let updated = apply_metadata(&source, Kind::Png, &edit).unwrap();
        let mut text = PNG_XMP_LEGACY.to_vec();
        text.extend_from_slice(xmp_packet("旧作者", "", "", false).as_bytes());
        assert!(
            !updated
                .windows(text.len())
                .any(|window| window == text.as_slice()),
            "旧布局的块应被替换"
        );
        assert_eq!(
            find_text_tag(&updated, "dc:creator").as_deref(),
            Some("新作者")
        );
        assert_eq!(
            crate::migration::extract(&updated, Kind::Png).xmp,
            vec![xmp_packet("新作者", "版权", "说明", false).into_bytes()]
        );
    }

    #[test]
    fn generic_declaration_never_drops_an_aigc_text_chunk() {
        let chunk = aigc_text_chunk();
        let source = png_with_chunk(&sample_png(), &chunk);
        let updated = apply_metadata(&source, Kind::Png, &generic_edit()).unwrap();
        assert!(
            updated
                .windows(chunk.len())
                .any(|window| window == chunk.as_slice()),
            "原件的 AIGC 文本块必须逐字节保留"
        );
        assert_eq!(
            find_text_tag(&updated, "dc:creator").as_deref(),
            Some("作者 & 合作方")
        );
        assert_platform_fields(
            read_evidence(&updated)
                .aigc
                .as_ref()
                .expect("声明应仍可读回"),
        );
        assert!(
            !String::from_utf8_lossy(&updated).contains("<AIGC:"),
            "声明不得被改写成别的形式"
        );
    }

    #[test]
    fn vendor_aigc_xmp_blocks_adding_a_generic_declaration() {
        for attribute_form in [true, false] {
            let error = apply_metadata(
                &png_with_aigc_xmp(attribute_form),
                Kind::Png,
                &generic_edit(),
            )
            .unwrap_err();
            assert!(error.contains("AIGC"), "{error}");
        }
    }

    #[test]
    fn personal_declaration_roundtrip_keeps_pixels_and_writes_only_dc_fields() {
        for (original, kind) in [(sample_jpeg(), Kind::Jpeg), (sample_png(), Kind::Png)] {
            let updated = apply_metadata(&original, kind, &generic_edit()).unwrap();
            let before = image::load_from_memory(&original).unwrap().to_rgb8();
            let after = image::load_from_memory(&updated).unwrap().to_rgb8();
            assert_eq!(before.into_raw(), after.into_raw());
            assert_eq!(
                find_text_tag(&updated, "dc:creator").as_deref(),
                Some("作者 & 合作方")
            );
            assert_eq!(
                find_text_tag(&updated, "dc:rights").as_deref(),
                Some("版权")
            );
            let text = String::from_utf8_lossy(&updated);
            assert!(!text.contains("AIGC"), "个人声明不得夹带任何 AIGC 字段");
            assert!(read_evidence(&updated).aigc.is_none());
        }
    }

    #[test]
    fn unknown_xmp_is_rejected_instead_of_erased() {
        let xmp = xmp_packet("", "", "", false).replace(
            "</rdf:Description>",
            "<dc:subject>保留标签</dc:subject></rdf:Description>",
        );
        let bytes = inject_png_text(&sample_png(), xmp.as_bytes()).unwrap();
        let error = apply_metadata(&bytes, Kind::Png, &generic_edit()).unwrap_err();
        assert!(error.contains("XMP"), "{error}");
    }

    #[test]
    fn a_known_packet_does_not_authorize_erasing_an_unknown_second_packet() {
        let bytes = apply_metadata(&sample_png(), Kind::Png, &generic_edit()).unwrap();
        let mut data = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
        data.extend_from_slice("<unknown>保留</unknown>".as_bytes());
        let mut mixed = bytes[..bytes.len() - 12].to_vec();
        mixed.extend(png_chunk(b"iTXt", &data));
        mixed.extend_from_slice(&bytes[bytes.len() - 12..]);
        assert!(apply_metadata(&mixed, Kind::Png, &generic_edit()).is_err());
    }

    #[test]
    fn unknown_xmp_in_tiff_gif_and_svg_sources_blocks_rewriting() {
        use crate::migration::fixtures;
        let packet = fixtures::sample_xmp();
        let tiff = fixtures::tiff_source(1, Some(&packet), None, 8, false);
        assert!(ensure_editable_xmp(&tiff, Kind::Tiff).is_err());
        let gif = fixtures::gif_with(Some(&packet), false);
        assert!(ensure_editable_xmp(&gif, Kind::Gif).is_err());
        let svg = fixtures::svg_with(Some(&packet));
        assert!(ensure_editable_xmp(&svg, Kind::Svg).is_err());
        // 没有 XMP 的源不受影响。
        assert!(
            ensure_editable_xmp(&fixtures::tiff_source(1, None, None, 8, false), Kind::Tiff)
                .is_ok()
        );
        assert!(ensure_editable_xmp(&fixtures::gif_with(None, false), Kind::Gif).is_ok());
    }

    #[test]
    fn raw_c2pa_text_is_only_an_unverified_clue() {
        let evidence = read_evidence(b"text c2pa text");
        assert!(evidence.c2pa.present);
        assert_eq!(evidence.c2pa.signature, "未验证");
        assert!(evidence.notes.iter().any(|note| note.contains("字节线索")));
        assert!(!evidence
            .notes
            .iter()
            .any(|note| note.contains("已发现 C2PA 容器")));
        assert!(!evidence.c2pa.parsed);
    }

    #[test]
    fn c2pa_manifest_is_reported_as_an_unverified_self_declaration() {
        // 按 OpenAI 导出文件的结构造清单：没有国标 AIGC 字段，AI 声明只在清单里。
        let store = crate::c2pa::fixtures::ai_store();
        let png = crate::migration::fixtures::png_with(None, None, None, Some((b"caBX", &store)));
        let evidence = read_evidence(&png);
        assert!(evidence.aigc.is_none(), "清单自述不是国标 AIGC 字段");
        assert_eq!(
            evidence.c2pa,
            C2paStatus {
                present: true,
                parsed: true,
                declares_ai: true,
                // 带签名盒子只说明签名存在；是否有效、是否可信都没有验证。
                signature: "存在，未验证".into(),
                trust: "未建立".into(),
                remote: "未验证".into(),
                generator: "OpenAI Media Service API".into(),
                agents: vec!["ChatGPT gpt-image".into()],
                source_types: vec!["trainedAlgorithmicMedia".into()],
                actions: vec!["c2pa.created".into(), "c2pa.converted".into()],
            }
        );
        assert!(evidence
            .notes
            .iter()
            .any(|note| note.contains("未经签名验证")));
    }

    use image::{ImageBuffer, Rgb};

    #[test]
    fn tool_stamp_is_inserted_without_touching_existing_bytes() {
        let packet = vendor_packet();
        let Stamped::Added(stamped) = stamp_packet(&packet) else {
            panic!("应能追加处理标识");
        };
        // 原有字节一个不动：只是在 RDF 结束标签前多出一段。
        let at = packet
            .windows(RDF_END.len())
            .rposition(|window| window == RDF_END.as_bytes())
            .unwrap();
        let block = tool_block(false);
        assert_eq!(&stamped[..at], &packet[..at]);
        assert_eq!(
            &stamped[at..at + block.len()],
            block.as_bytes(),
            "插入的必须正好是纯钧的那一段"
        );
        assert_eq!(&stamped[at + block.len()..], &packet[at..]);
        // 原件已有 CreatorTool，不覆盖，只写处理软件字段。
        let text = String::from_utf8(stamped.clone()).unwrap();
        assert_eq!(text.matches("CreatorTool").count(), 1);
        assert!(text.contains("xmp:CreatorTool=\"示例相机\""));
        // 声明与其他字段照样读得出，内容不变。
        assert_platform_fields(&find_aigc(&stamped).expect("声明必须原样可读"));
        assert!(text.contains("<xmp:Rating>3</xmp:Rating>"));
        assert!(carries_tool_stamp(&stamped));
        // 再追加一次不会重复。
        assert_eq!(stamp_packet(&stamped), Stamped::Already);
    }

    #[test]
    fn tool_stamp_adds_creator_tool_only_when_the_packet_has_none() {
        let bare = "<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:creator>原作者</dc:creator></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>"
            .as_bytes()
            .to_vec();
        let Stamped::Added(stamped) = stamp_packet(&bare) else {
            panic!("应能追加处理标识");
        };
        let text = String::from_utf8(stamped).unwrap();
        assert!(text.contains(&format!("xmp:CreatorTool=\"{TOOL}\"")));
        assert!(text.contains(&format!("tiff:ProcessingSoftware=\"{TOOL}\"")));
        assert!(text.contains("<dc:creator>原作者</dc:creator>"));
        // 与纯钧自己写出的带标识的包是同一种形式，之后仍按已知包处理。
        assert_eq!(
            stamp_packet(xmp_packet("原作者", "", "", false).as_bytes()),
            Stamped::Added(xmp_packet("原作者", "", "", true).into_bytes())
        );
    }

    #[test]
    fn tool_stamp_leaves_packets_it_cannot_extend_safely() {
        assert_eq!(
            stamp_packet(&[0xFF, 0xFE, 0x00, 0x41]),
            Stamped::Skipped("XMP 包不是 UTF-8 编码")
        );
        assert_eq!(
            stamp_packet(b"<x:xmpmeta></x:xmpmeta>"),
            Stamped::Skipped("XMP 包结构无法识别")
        );
        // RDF 绑定在别的前缀上：认不出结束标签，不猜。
        let other_prefix = "<x:xmpmeta><r:RDF xmlns:r=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><r:Description/></r:RDF></x:xmpmeta>";
        assert_eq!(
            stamp_packet(other_prefix.as_bytes()),
            Stamped::Skipped("XMP 包结构无法识别")
        );
        // 别家已写处理软件字段：不叠加第二个同名属性。
        let taken = String::from_utf8(vendor_packet())
            .unwrap()
            .replace(
                "xmp:CreatorTool=\"示例相机\"",
                "xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" xmp:CreatorTool=\"示例相机\" tiff:ProcessingSoftware=\"示例修图\"",
            );
        assert_eq!(
            stamp_packet(taken.as_bytes()),
            Stamped::Skipped("XMP 里已有其他软件的处理记录")
        );
    }

    #[test]
    fn editing_a_personal_declaration_keeps_an_existing_tool_stamp() {
        let edit = MetaEdit {
            policy: "addGeneric".into(),
            author: "新作者".into(),
            copyright: String::new(),
            description: String::new(),
            stamp: false,
        };
        let packets = |bytes: &Vec<u8>| crate::migration::extract(bytes, Kind::Png).xmp;

        // 只带处理标识的包也是已知包：仅改元数据时补上作者，标识跟着走。
        let stamped = inject_png_text(&sample_png(), tool_packet().as_bytes()).unwrap();
        assert!(has_tool_stamp(&stamped, Kind::Png));
        let updated = apply_metadata(&stamped, Kind::Png, &edit).unwrap();
        assert_eq!(
            packets(&updated),
            vec![xmp_packet("新作者", "", "", true).into_bytes()]
        );
        assert!(ensure_editable_xmp(&updated, Kind::Png).is_ok());

        // 旧版纯钧导出的包没有标识：仅改元数据时保持原样，不凭空补写。
        let legacy = inject_png_text(
            &sample_png(),
            xmp_packet("旧作者", "", "", false).as_bytes(),
        )
        .unwrap();
        let updated = apply_metadata(&legacy, Kind::Png, &edit).unwrap();
        assert_eq!(
            packets(&updated),
            vec![xmp_packet("新作者", "", "", false).into_bytes()]
        );
        assert!(!has_tool_stamp(&updated, Kind::Png));

        // 重编码路径要求带标识，由 `stamp` 决定。
        let edit = MetaEdit {
            stamp: true,
            ..edit
        };
        let updated = apply_metadata(&legacy, Kind::Png, &edit).unwrap();
        assert_eq!(
            packets(&updated),
            vec![xmp_packet("新作者", "", "", true).into_bytes()]
        );
    }

    #[test]
    fn tool_stamp_is_reported_as_processing_software() {
        let stamped = inject_png_text(&sample_png(), tool_packet().as_bytes()).unwrap();
        let evidence = read_evidence(&stamped);
        assert_eq!(evidence.auxiliary, vec![format!("处理软件：{TOOL}")]);
        assert!(evidence.aigc.is_none(), "处理标识不是 AIGC 声明");
        assert!(read_evidence(&sample_png()).auxiliary.is_empty());
    }

    fn sample_jpeg() -> Vec<u8> {
        let image: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_pixel(8, 6, Rgb([20, 40, 60]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        bytes
    }

    fn sample_png() -> Vec<u8> {
        let image: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_pixel(8, 6, Rgb([20, 40, 60]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn missing_declaration_is_not_called_human() {
        let evidence = read_evidence(&sample_jpeg());
        assert!(evidence.aigc.is_none());
        assert!(evidence
            .notes
            .iter()
            .any(|note| note.contains("不等于非 AI")));
    }
}
