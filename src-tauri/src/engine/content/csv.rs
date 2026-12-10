//! CSV 追加型内容的按行合并。
//!
//! 语义（T-33 用户裁定）：内容根声明 `mergeMode: "csv-rows"` 且目标以 `.csv`
//! 结尾时，包文件不是整文件覆盖，而是把**物理行**并进目标；重复行不重复追加。
//! 合并文件由「基线 + 所有启用包的贡献」重算，所以卸载/停用/重建不依赖操作顺序。
//!
//! 基线只记一次：`backups/merge-base/{rootId}/{path}`。第一个合并包安装时从目标
//! 复制（目标不存在就写空基线）；之后的包只追加，不再改基线。

use std::collections::HashSet;

use super::*;

pub(super) fn is_merge_candidate(merge_mode: bool, path: &str) -> bool {
    merge_mode && path.to_ascii_lowercase().ends_with(".csv")
}

/// 合并一个目标：基线 + 已启用包的贡献（可选替换/跳过某个包）。
///
/// `extra` 给"正在安装/启用"的包用：它还没写进 ownership，或 payload 刚被替换。
/// 返回空字节表示目标应当不存在（没有基线内容，也没有贡献）。
pub(super) fn compose_csv(
    layout: &LauncherLayout,
    instance_id: &str,
    root_id: &str,
    path: &str,
    packs: &[InstalledPack],
    skip_pack: Option<&str>,
    extra: Option<(&str, i64, &[u8])>,
) -> LauncherResult<Vec<u8>> {
    let key = ref_key(root_id, path);
    let mut additions: Vec<(i64, String, Vec<u8>)> = Vec::new();

    for pack in packs {
        if skip_pack == Some(pack.pack_id.as_str()) {
            continue;
        }
        let Some(ownership) = pack.ownership.as_ref() else {
            continue;
        };
        let Some(file) = ownership
            .files
            .iter()
            .find(|file| file.merge && ref_key(&file.root_id, &file.path) == key)
        else {
            continue;
        };
        let enabled = pack
            .state
            .as_ref()
            .map(|state| state.enabled)
            .unwrap_or(true);
        if !enabled || extra.as_ref().map(|(id, _, _)| *id) == Some(pack.pack_id.as_str()) {
            continue;
        }
        let source = layout
            .pack_payload_dir(instance_id, &pack.pack_id)?
            .join(&file.root_id)
            .join(&file.path);
        let bytes = std::fs::read(&source).map_err(|e| {
            LauncherErrorDto::new(
                ErrorCode::ContentBroken,
                "合并内容的包内副本已丢失，无法重算 CSV",
            )
            .detail(format!(
                "pack={} source={}：{e}",
                pack.pack_id,
                source.display()
            ))
        })?;
        additions.push((
            pack.state.as_ref().map(|state| state.order).unwrap_or(0),
            pack.pack_id.clone(),
            bytes,
        ));
    }

    if let Some((id, order, bytes)) = extra {
        additions.push((order, id.to_string(), bytes.to_vec()));
    }
    additions.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let base_path = layout.merge_base_path(instance_id, root_id, path)?;
    let base = if base_path.is_file() {
        std::fs::read(&base_path).map_err(|e| io_failure("读取 CSV 合并基线", &base_path, &e))?
    } else {
        Vec::new()
    };
    Ok(merge_rows(&base, &additions))
}

/// 重建 / 诊断用：按当前所有启用包重算一个合并目标。
pub(crate) fn compose_csv_for_path(
    layout: &LauncherLayout,
    instance_id: &str,
    root_id: &str,
    path: &str,
) -> LauncherResult<Vec<u8>> {
    let packs = load_installed(layout, instance_id)?;
    compose_csv(layout, instance_id, root_id, path, &packs, None, None)
}

const BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

fn strip_bom(bytes: &[u8]) -> (bool, &[u8]) {
    if bytes.starts_with(BOM) {
        (true, &bytes[BOM.len()..])
    } else {
        (false, bytes)
    }
}

fn line_ending(bytes: &[u8]) -> Option<&'static [u8]> {
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            return Some(if index > 0 && bytes[index - 1] == b'\r' {
                b"\r\n"
            } else {
                b"\n"
            });
        }
        index += 1;
    }
    None
}

/// 物理行切分：`\r\n` 与 `\n` 都认，去掉行尾 `\r`，丢弃空行。
fn rows(bytes: &[u8]) -> Vec<&[u8]> {
    bytes
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty())
        .collect()
}

fn merge_rows(base: &[u8], additions: &[(i64, String, Vec<u8>)]) -> Vec<u8> {
    let (base_bom, base_body) = strip_bom(base);
    let mut first_addition_bom = false;
    let mut eol = line_ending(base_body);

    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut out_rows: Vec<Vec<u8>> = rows(base_body)
        .into_iter()
        .map(|line| {
            seen.insert(line.to_vec());
            line.to_vec()
        })
        .collect();

    for (_, _, bytes) in additions {
        let (bom, body) = strip_bom(bytes);
        first_addition_bom |= bom;
        if eol.is_none() {
            eol = line_ending(body);
        }
        for line in rows(body) {
            if seen.insert(line.to_vec()) {
                out_rows.push(line.to_vec());
            }
        }
    }

    if out_rows.is_empty() {
        return Vec::new();
    }
    let eol = eol.unwrap_or(b"\n");
    let bom = base_bom || (base.is_empty() && first_addition_bom);
    let mut out = Vec::new();
    if bom {
        out.extend_from_slice(BOM);
    }
    for line in out_rows {
        out.extend_from_slice(&line);
        out.extend_from_slice(eol);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(order: i64, id: &str, bytes: &[u8]) -> (i64, String, Vec<u8>) {
        (order, id.to_string(), bytes.to_vec())
    }

    #[test]
    fn merge_rows_keeps_base_order_dedupes_and_preserves_bom_crlf() {
        let base = b"\xEF\xBB\xBFa,b\r\nc,d\r\n";
        let merged = merge_rows(
            base,
            &[
                add(0, "one", b"c,d\r\ne,f\r\n"),
                add(1, "two", b"e,f\r\ng,h\r\n"),
            ],
        );
        assert_eq!(
            merged,
            b"\xEF\xBB\xBFa,b\r\nc,d\r\ne,f\r\ng,h\r\n".to_vec(),
            "基线行不重复，贡献按 order 追加，BOM/CRLF 保留"
        );
    }

    #[test]
    fn merge_rows_without_base_uses_pack_bom_and_ending() {
        let merged = merge_rows(b"", &[add(0, "one", b"\xEF\xBB\xBFa\nb\n")]);
        assert_eq!(merged, b"\xEF\xBB\xBFa\nb\n".to_vec());
    }
}
