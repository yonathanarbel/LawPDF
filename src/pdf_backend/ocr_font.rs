//! A searchable copy needs real PDF font codes. Use a compact CID map for
//! this document and a ToUnicode table, including for characters without a
//! visible glyph. Text rendering mode 3 leaves the original pixels untouched.
use super::*;
use crate::model::OcrPage;
use crate::page_geometry::PageGeometry;
use std::fmt::Write;

pub(super) struct Font {
    pub id: ObjectId,
    codes: HashMap<char, u16>,
    widths: Vec<i64>,
}

impl Font {
    pub fn embed(doc: &mut Document, pages: &[OcrPage]) -> Result<Self> {
        let data = crate::hebrew::FONT;
        let face = ttf_parser::Face::parse(data, 0).map_err(|_| anyhow!("Invalid OCR font"))?;
        let mut codes = HashMap::new();
        let mut widths = vec![500];
        let mut glyphs = vec![0, 0];
        let mut map = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /LawPDF-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        let mut entries = Vec::new();
        for ch in std::iter::once(' ').chain(pages.iter().flat_map(|p| p.chars())) {
            if codes.contains_key(&ch) || ch.is_control() {
                continue;
            }
            let code = u16::try_from(widths.len()).context("Too many distinct OCR characters")?;
            codes.insert(ch, code);
            let glyph = face.glyph_index(ch).unwrap_or(ttf_parser::GlyphId(0));
            glyphs.extend_from_slice(&glyph.0.to_be_bytes());
            let width = face.glyph_hor_advance(glyph).unwrap_or(500);
            widths.push((i64::from(width) * 1000 / i64::from(face.units_per_em())).max(0));
            let mut entry = format!("<{code:04X}> <");
            for unit in ch.encode_utf16(&mut [0; 2]) {
                write!(entry, "{unit:04X}")?;
            }
            entry.push_str(">\n");
            entries.push(entry);
        }
        for block in entries.chunks(100) {
            writeln!(map, "{} beginbfchar", block.len())?;
            for entry in block {
                map.push_str(entry);
            }
            map.push_str("endbfchar\n");
        }
        map.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
        let cmap = doc.add_object(Stream::new(dictionary! {}, map.into_bytes()));
        let gids = doc.add_object(Stream::new(dictionary! {}, glyphs));
        let file = doc.add_object(Stream::new(
            dictionary! { "Length1" => data.len() as i64 },
            data.to_vec(),
        ));
        let bbox = face.global_bounding_box();
        let name = "FrankRuhlLibre-Regular";
        let desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor", "FontName" => name, "Flags" => 4,
            "FontBBox" => vec![bbox.x_min.into(),bbox.y_min.into(),bbox.x_max.into(),bbox.y_max.into()],
            "Ascent" => face.ascender() as i64, "Descent" => face.descender() as i64,
            "ItalicAngle" => 0, "CapHeight" => face.capital_height().unwrap_or(700) as i64,
            "StemV" => 80, "FontFile2" => file
        });
        let descendant = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => name,
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0
            },
            "FontDescriptor" => desc, "CIDToGIDMap" => gids,
            "W" => vec![Object::Integer(0),Object::Array(widths.iter().copied().map(Object::Integer).collect())]
        });
        let id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => name, "Encoding" => "Identity-H",
            "DescendantFonts" => vec![Object::Reference(descendant)], "ToUnicode" => cmap
        });
        Ok(Self { id, codes, widths })
    }

    pub fn content(
        &self,
        page: &OcrPage,
        size: (f32, f32),
        geometry: PageGeometry,
        name: &[u8],
    ) -> Result<Vec<u8>> {
        let mut ops = vec![
            Operation::new("q", vec![]),
            Operation::new("BT", vec![]),
            Operation::new("Tr", vec![3.into()]),
        ];
        let (a, b) = match geometry.rotation.rem_euclid(360) {
            90 => (0., 1.),
            180 => (-1., 0.),
            270 => (0., -1.),
            _ => (1., 0.),
        };
        let mut put = |text: &str, x: f32, y: f32, height: f32, width: f32| -> Result<()> {
            let mut bytes = Vec::with_capacity(text.len() * 2);
            let mut natural = 0.;
            for ch in crate::hebrew::visual_line(text).chars() {
                let code = self.codes.get(&ch).copied().unwrap_or(self.codes[&' ']);
                bytes.extend_from_slice(&code.to_be_bytes());
                natural += self.widths[code as usize] as f32 * height / 1000.;
            }
            if bytes.is_empty() {
                return Ok(());
            }
            let scale = (width / natural.max(0.01)).clamp(0.02, 25.);
            let (x, y) = geometry.to_pdf((x, y));
            ops.push(Operation::new(
                "Tf",
                vec![Object::Name(name.to_vec()), height.into()],
            ));
            ops.push(Operation::new(
                "Tm",
                vec![
                    Object::Real(a * scale),
                    Object::Real(b * scale),
                    Object::Real(-b),
                    Object::Real(a),
                    x.into(),
                    y.into(),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::String(bytes, StringFormat::Hexadecimal)],
            ));
            Ok(())
        };
        // Only use boxes if every word is grounded. Partial recognizer metadata
        // must never lose text from the searchable layer.
        let mut end = 0;
        let complete = !page.words.is_empty()
            && page.valid_words()
            && page.words.iter().all(|word| {
                let space = page[end..word.start].trim().is_empty();
                end = word.end;
                space
            })
            && page[end..].trim().is_empty();
        if complete {
            let mut line = Vec::new();
            let mut last = 0;
            let mut emit = |line: &mut Vec<&crate::model::OcrWord>| -> Result<()> {
                line.sort_by(|a, b| a.bounds.left.total_cmp(&b.bounds.left));
                for word in line.drain(..) {
                    let rect = word.page_rect(size.0, size.1);
                    put(
                        &page[word.start..word.end],
                        rect.left,
                        rect.bottom + rect.height() * 0.11,
                        rect.height().max(0.1),
                        rect.width(),
                    )?;
                }
                Ok(())
            };
            for word in &page.words[..] {
                if page[last..word.start].contains('\n') {
                    emit(&mut line)?;
                }
                line.push(word);
                last = word.end;
            }
            emit(&mut line)?;
        } else {
            // Legacy caches and cloud OCR have no word boxes.
            let lines = ocr_pdf_lines(page);
            let dy = (size.1 * 0.9 / (lines.len() + 1) as f32).min(12.);
            for (i, line) in lines.iter().enumerate() {
                let width = (line.chars().count() as f32 * dy * 0.42).min(size.0 * 0.9);
                let x = if crate::hebrew::rtl_first(line) {
                    size.0 * 0.95 - width
                } else {
                    size.0 * 0.05
                };
                put(
                    line,
                    x,
                    size.1 * 0.95 - (i + 1) as f32 * dy,
                    dy * 0.8,
                    width,
                )?;
            }
        }
        ops.extend([Operation::new("ET", vec![]), Operation::new("Q", vec![])]);
        Content { operations: ops }
            .encode()
            .context("failed to encode Unicode OCR layer")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::OcrWord;

    #[test]
    fn positioned_copy_preserves_rotated_scans_inherited_images_and_existing_fonts() {
        let dir = tempfile::tempdir().unwrap();
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr/hebrew-scan.pdf");
        let engine = NativePdfEngine::new().unwrap();
        let text = "משפט";
        let page = OcrPage {
            text: text.into(),
            words: vec![
                OcrWord::from_pixels(0..text.len(), [66., 18., 15., 4.], (100., 100.)).unwrap(),
            ]
            .into(),
            bilingual: true,
        };
        for angle in [0, 90, 180, 270] {
            let mut doc = Document::load(&file).unwrap();
            let id = doc.get_pages()[&1];
            let page_dict = doc.get_object_mut(id).unwrap().as_dict_mut().unwrap();
            page_dict.set("Rotate", angle);
            let parent = page_dict.get(b"Parent").unwrap().as_reference().unwrap();
            let mut resources = page_dict.remove(b"Resources").unwrap();
            let fonts = dictionary! {"LawPDFOCR" => dictionary!{
                "Type"=>"Font", "Subtype"=>"Type1", "BaseFont"=>"Courier"
            }};
            resources.as_dict_mut().unwrap().set("Font", fonts);
            doc.get_object_mut(parent)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Resources", resources);
            let source = dir.path().join(format!("scan-{angle}.pdf"));
            let output = dir.path().join(format!("searchable-{angle}.pdf"));
            doc.save(&source).unwrap();
            let original = engine.render_page(&source, 0, 0.5).unwrap();
            let size = if angle % 180 == 0 {
                (612., 792.)
            } else {
                (792., 612.)
            };
            save_with_ocr_pages(&source, &output, &[size], std::slice::from_ref(&page)).unwrap();
            let result = engine.render_page(&output, 0, 0.5).unwrap();
            assert!(
                original.rgba == result.rgba,
                "changed pixels at {angle} degrees"
            );
            let restored = engine.load_page_text(&output, 0).unwrap();
            assert!(restored.contains(text), "rotation {angle}: {restored:?}");
            let copy = Document::load(&output).unwrap();
            let dict = copy.get_dictionary(copy.get_pages()[&1]).unwrap();
            let fonts = dict
                .get(b"Resources")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Font")
                .unwrap()
                .as_dict()
                .unwrap();
            assert!(fonts.has(b"LawPDFOCR") && fonts.has(b"LawPDFOCR1"));
        }
    }

    #[test]
    fn hebrew_searchable_copy_round_trips_without_changing_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr/hebrew-scan.pdf");
        let target = dir.path().join("searchable.pdf");
        let engine = NativePdfEngine::new().unwrap();
        let original = engine.render_page(&file, 0, 0.75).unwrap();
        let text = "בית המשפט העליון\nסעיף 12 לחוק החוזים\nבג״ץ 1234/25\nLegal symbols: § 79 — “consideration”";
        save_with_ocr_text(&file, &target, &[(612., 792.)], &[text.into()]).unwrap();
        let restored = engine.load_page_text(&target, 0).unwrap();
        assert!(restored.contains("בית המשפט העליון"), "{restored:?}");
        assert!(restored.contains("סעיף 12 לחוק החוזים"), "{restored:?}");
        assert!(restored.contains("בג״ץ 1234/25"), "{restored:?}");
        assert!(restored.contains("§ 79 — “consideration”"), "{restored:?}");
        assert_eq!(
            engine.render_page(&target, 0, 0.75).unwrap().rgba,
            original.rgba
        );
        let before = std::fs::read(&target).unwrap();
        assert!(save_with_ocr_text(&file, &target, &[(612., 792.)], &["  ".into()]).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), before);
    }
}
