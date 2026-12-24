//! Read only the XML needed for Office previews. Never extract files or open external targets.
use super::{xml_rows, xml_text, Content};
use quick_xml::{events::Event, Reader, XmlVersion};
use std::{collections::HashMap, fs::File, io::Read, path::Path};
use zip::ZipArchive;

fn part(zip: &mut ZipArchive<File>, name: &str, limit: u64) -> Option<String> {
    let entry = zip.by_name(name).ok()?;
    let truncated = entry.size() > limit;
    let mut bytes = Vec::new();
    entry.take(limit).read_to_end(&mut bytes).ok()?;
    // Keep complete characters when the preview boundary splits a code point.
    // Invalid bytes within the part or an incomplete file still fail.
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(e) if truncated && e.utf8_error().error_len().is_none() => {
            let end = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(end);
            String::from_utf8(bytes).ok()
        }
        Err(_) => None,
    }
}

// Sheet/slide numbers are storage names, not their current display order.
fn ordered_parts(
    zip: &mut ZipArchive<File>,
    suffix: &str,
    count: usize,
) -> Option<Vec<(usize, String)>> {
    let (root, document, folder, kind, element) = match suffix {
        "xlsx" => ("xl", "workbook", "worksheets", "worksheet", "sheet"),
        "pptx" => ("ppt", "presentation", "slides", "slide", "sldId"),
        _ => return None,
    };
    let manifest = format!("{root}/{document}.xml");
    let rels = format!("{root}/_rels/{document}.xml.rels");
    let prefix = format!("{root}/{folder}/");
    // Some minimal packages omit both metadata parts. Only in this case
    // use numbered entries. Never guess around a hidden sheet or broken link.
    if zip.index_for_name(&manifest).is_none() && zip.index_for_name(&rels).is_none() {
        let stem = format!(
            "{prefix}{}",
            if suffix == "xlsx" { "sheet" } else { "slide" }
        );
        let mut entries: Vec<_> = zip
            .file_names()
            .filter_map(|path| {
                let n = path
                    .strip_prefix(&stem)?
                    .strip_suffix(".xml")?
                    .parse::<u32>()
                    .ok()?;
                Some((n, path))
            })
            .collect();
        entries.sort_unstable_by_key(|&(n, _)| n);
        return Some(
            entries
                .into_iter()
                .take(count)
                .enumerate()
                .map(|(index, (_, name))| (index + 1, name.to_owned()))
                .collect(),
        );
    }

    const METADATA_LIMIT: u64 = 2 << 20;
    let links = part(zip, &rels, METADATA_LIMIT)?;
    let mut targets = HashMap::new();
    let mut reader = Reader::from_str(&links);
    let kind = format!("/{kind}");
    while let Ok(event) = reader.read_event() {
        let tag = match event {
            Event::Start(t) | Event::Empty(t) if t.local_name().as_ref() == b"Relationship" => t,
            Event::Eof => break,
            _ => continue,
        };
        let attr = |name: &str| {
            tag.try_get_attribute(name)
                .ok()??
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|s| s.into_owned())
        };
        if attr("TargetMode").is_some_and(|mode| mode != "Internal")
            || attr("Type").is_some_and(|ty| !ty.ends_with(&kind))
        {
            continue;
        }
        let (Some(id), Some(target)) = (attr("Id"), attr("Target")) else {
            continue;
        };
        let path = match target.strip_prefix('/') {
            Some(absolute) => absolute.to_owned(),
            None => format!("{root}/{}", target.trim_start_matches("./")),
        };
        if path
            .strip_prefix(&prefix)
            .is_some_and(|name| name.ends_with(".xml") && !name.contains(['/', '\\', ':']))
            && zip.index_for_name(&path).is_some()
        {
            targets.insert(id, path);
        }
    }

    let xml = part(zip, &manifest, METADATA_LIMIT)?;
    let mut reader = Reader::from_str(&xml);
    let mut result = Vec::new();
    let mut position = 0;
    while let Ok(event) = reader.read_event() {
        let tag = match event {
            Event::Start(t) | Event::Empty(t) if t.local_name().as_ref() == element.as_bytes() => t,
            Event::Eof => break,
            _ => continue,
        };
        position += 1;
        if tag
            .try_get_attribute("state")
            .ok()?
            .is_some_and(|a| a.value.as_ref() != b"visible")
        {
            continue;
        }
        // A slide's unqualified id is numeric. Follow its namespaced relationship ID.
        let id = tag
            .attributes()
            .flatten()
            .find(|a| a.key.prefix().is_some() && a.key.local_name().as_ref() == b"id");
        let Some(id) = id.and_then(|a| a.normalized_value(XmlVersion::Implicit1_0).ok()) else {
            continue;
        };
        if let Some(path) = targets.remove(id.as_ref()) {
            result.push((position, path));
            if result.len() == count {
                break;
            }
        }
    }
    Some(result)
}

pub(super) fn office(path: &Path, suffix: &str, big: bool) -> Option<Content> {
    if suffix == "zip" && !big {
        return None;
    }
    let mut zip = ZipArchive::new(File::open(path).ok()?).ok()?;
    let limit = if big { 2 << 20 } else { 128 << 10 };
    match suffix {
        "zip" => Some(Content::Text(
            zip.file_names()
                .take(500)
                .map(|s| s.chars().take(256).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n"),
        )),
        "xlsx" => {
            let (_, name) = ordered_parts(&mut zip, suffix, 1)?.pop()?;
            let names = part(&mut zip, "xl/sharedStrings.xml", limit).unwrap_or_default();
            let table = xml_rows(&names, &[], true, 8192)
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            let sheet = part(&mut zip, &name, limit)?;
            Some(Content::Sheet(xml_rows(
                &sheet,
                &table,
                false,
                if big { 800 } else { 6 },
            )))
        }
        "docx" => Some(Content::Text(xml_text(
            &part(&mut zip, "word/document.xml", limit)?,
            if big { 131072 } else { 1024 },
        ))),
        _ => {
            let mut text = String::new();
            for (n, name) in ordered_parts(&mut zip, suffix, if big { 40 } else { 1 })? {
                if let Some(xml) = part(&mut zip, &name, 256 << 10) {
                    text.push_str(&format!("—  {n}  —\n{}\n", xml_text(&xml, 8192)));
                }
            }
            (!text.is_empty()).then_some(Content::Text(text))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::fixture;
    use std::io::Write;

    fn package<T: AsRef<[u8]>>(base: &Path, entries: &[(&str, T)]) -> std::path::PathBuf {
        let path = base.join("office.zip");
        let mut zip = zip::ZipWriter::new(File::create_new(&path).unwrap());
        for (name, text) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_ref()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn shared_and_inline_excel_strings_keep_rich_text_without_phonetic_guides() {
        fixture(|base| {
            let path = package(
                base,
                &[
                    (
                        "xl/sharedStrings.xml",
                        r#"<sst>
                            <si><t>東京</t><rPh sb="0" eb="2"><t>とうきょう</t></rPh></si>
                            <si><r><t>大</t></r><r><t>阪</t></r><rPh><t>おおさか</t></rPh></si>
                            <si><t>末尾</t></si>
                        </sst>"#,
                    ),
                    (
                        "xl/worksheets/sheet1.xml",
                        r#"<row xmlns:x="urn:x">
                            <c t="s"><v>0</v></c>
                            <c t="s"><v>1</v></c>
                            <c t="inlineStr"><is>
                                <r><t>京都</t></r><r><t>&amp;神戸</t></r>
                                <x:rPh><x:t>きょうと</x:t></x:rPh><rPh><t>こうべ</t></rPh>
                            </is></c>
                            <c t="s"><v>2</v></c>
                        </row>"#,
                    ),
                ],
            );
            for big in [true, false] {
                let Some(Content::Sheet(rows)) = office(&path, "xlsx", big) else {
                    panic!("missing worksheet preview");
                };
                assert_eq!(rows[0], ["東京", "大阪", "京都&神戸", "末尾"]);
            }
        });
    }

    #[test]
    fn workbook_follows_first_visible_sheet_instead_of_first_file() {
        fixture(|base| {
            let path = package(
                base,
                &[
                    (
                        "xl/workbook.xml",
                        r#"<workbook><sheets>
                  <sheet state="hidden" r:id="a"/>
                  <sheet r:id="b" state="veryHidden"/>
                  <sheet r:id="c" state="visible"/>
                  <sheet r:id="d"/>
                </sheets></workbook>"#,
                    ),
                    (
                        "xl/_rels/workbook.xml.rels",
                        r#"<Relationships>
                  <Relationship Id="a" Target="worksheets/sheet1.xml"/>
                  <Relationship Id="b" Target="worksheets/sheet2.xml"/>
                  <Relationship Id="d" Target="worksheets/sheet3.xml"/>
                  <Relationship Id="c" Type="office/worksheet" Target="/xl/worksheets/sheet8.xml"/>
                </Relationships>"#,
                    ),
                    (
                        "xl/worksheets/sheet1.xml",
                        "<row><c><v>hidden</v></c></row>",
                    ),
                    (
                        "xl/worksheets/sheet2.xml",
                        "<row><c><v>secret</v></c></row>",
                    ),
                    ("xl/worksheets/sheet3.xml", "<row><c><v>last</v></c></row>"),
                    (
                        "xl/worksheets/sheet8.xml",
                        "<row><c><v>年度总结</v></c></row>",
                    ),
                ],
            );
            for big in [true, false] {
                assert!(
                    matches!(office(&path, "xlsx", big), Some(Content::Sheet(rows)) if rows[0] == ["年度总结"])
                );
            }
        });
    }

    #[test]
    fn workbook_with_no_visible_internal_targets_does_not_guess_sheet_one() {
        fixture(|base| {
            let path = package(
                base,
                &[
                    (
                        "xl/workbook.xml",
                        r#"<sheets><sheet r:id="e"/><sheet r:id="m"/><sheet r:id="h" state="hidden"/></sheets>"#,
                    ),
                    (
                        "xl/_rels/workbook.xml.rels",
                        r#"<Relationships>
                  <Relationship Id="e" TargetMode="External" Target="worksheets/sheet1.xml"/>
                  <Relationship Id="h" Target="worksheets/sheet1.xml"/>
                </Relationships>"#,
                    ),
                    (
                        "xl/worksheets/sheet1.xml",
                        "<row><c><v>secret</v></c></row>",
                    ),
                ],
            );
            assert!(office(&path, "xlsx", true).is_none());
        });
    }

    #[test]
    fn slides_follow_presentation_order_across_deleted_files_and_broken_references() {
        fixture(|base| {
            let path = package(
                base,
                &[
                    (
                        "ppt/presentation.xml",
                        r#"<p:sldIdLst>
                    <p:sldId id="314" links:id="b"/><p:sldId id="82" links:id="gone"/>
                    <p:sldId id="41" links:id="missing"/><p:sldId id="93" links:id="a"/>
                </p:sldIdLst>"#,
                    ),
                    (
                        "ppt/_rels/presentation.xml.rels",
                        r#"<Relationships>
                    <Relationship Id="a" Target="slides/slide1.xml"/>
                    <Relationship Id="gone" Target="slides/slide2.xml"/>
                    <Relationship Id="b" Type="office/slide" Target="slides/slide9.xml"/>
                </Relationships>"#,
                    ),
                    ("ppt/slides/slide1.xml", "<a:p><a:t>最后</a:t></a:p>"),
                    ("ppt/slides/slide9.xml", "<a:p><a:t>最先</a:t></a:p>"),
                ],
            );
            assert!(
                matches!(office(&path, "pptx", false), Some(Content::Text(s)) if s.contains("最先") && !s.contains("最后"))
            );
            let Some(Content::Text(text)) = office(&path, "pptx", true) else {
                panic!("missing full slide text");
            };
            assert_eq!(
                text.split_whitespace().collect::<Vec<_>>(),
                ["—", "1", "—", "最先", "—", "4", "—", "最后"]
            );
        });
    }

    #[test]
    fn a_split_character_preserves_the_readable_document_and_shared_strings() {
        fixture(|base| {
            let cut = |s: &str| format!("{s}{}中", " ".repeat((128 << 10) - s.len() - 1));
            let path = package(
                base,
                &[
                    ("word/document.xml", &cut("<w:p><w:t>中文开头</w:t></w:p>")),
                    ("xl/sharedStrings.xml", &cut("<si><t>已读取</t></si>")),
                    (
                        "xl/worksheets/sheet1.xml",
                        &cut(r#"<row><c t="s"><v>0</v></c></row>"#),
                    ),
                ],
            );
            assert!(
                matches!(office(&path, "docx", false), Some(Content::Text(s)) if s.contains("中文开头"))
            );
            assert!(
                matches!(office(&path, "xlsx", false), Some(Content::Sheet(rows)) if rows[0] == ["已读取"])
            );
        });
    }

    #[test]
    fn invalid_utf8_in_the_body_or_at_eof_is_not_preview_truncation() {
        fixture(|base| {
            let path = package(
                base,
                &[("bad", b"a\xffb".as_slice()), ("incomplete", b"a\xe4")],
            );
            let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
            assert!(part(&mut zip, "bad", 2).is_none());
            assert!(part(&mut zip, "incomplete", 2).is_none());
        });
    }

    #[test]
    fn every_utf8_boundary_retains_exactly_the_complete_prefix() {
        fixture(|base| {
            let text = "A€文🌱üZ";
            let path = package(base, &[("xml", text)]);
            let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
            for n in 0..=text.len() {
                assert_eq!(
                    part(&mut zip, "xml", n as u64).unwrap(),
                    &text[..text.floor_char_boundary(n)]
                );
            }
        });
    }
}
