//! Linux system font registry backed by fontconfig's font list, with font
//! files memory-mapped and interpreted by `read-fonts`. It intentionally
//! exposes the same registry API as the macOS CoreText implementation so
//! hosts are platform-independent.

mod native;

use super::{
    FaceSource, FallbackManifest, FamilyInfo, ManifestFace, ProjectDescriptors, ProjectStyle,
    ScriptFallback, StyleInfo, content_key, select_face, source_key, web_synthesis,
};
use crate::answers::Query;
use crate::file_version::FileVersion;
use crate::font::{
    FaceFacts, FaceId, FaceInfo, FontBytes, FontDesc, FontResolver, WGHT, WebDescriptors,
};
use read_fonts::{FontRef, TableProvider};
use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Errors from registering fonts with the registry.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("the data is not a font the web font sanitizer accepts")]
    NotAFont,
    #[error("unknown face {0}")]
    UnknownFace(u32),
    #[error("unknown font blob {0}")]
    UnknownBlob(String),
    #[error("font blob {blob} has no face {index}: {source}")]
    Subset {
        blob: String,
        index: u32,
        source: read_fonts::ReadError,
    },
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FontMemoryUsage {
    pub files: usize,
    pub file_bytes: u64,
    pub table_fonts: usize,
    pub table_font_bytes: u64,
    pub blobs: usize,
    pub blob_bytes: u64,
    pub sources: usize,
    pub source_bytes: u64,
    pub project_faces: usize,
    pub project_face_bytes: u64,
    pub faces: usize,
    pub face_bytes: u64,
    pub subsets: usize,
    pub subset_bytes: u64,
    pub unique_full_bytes: u64,
    pub total_unique_payload_bytes: u64,
}

fn unique_font_bytes<'a>(fonts: impl IntoIterator<Item = &'a FontBytes>) -> u64 {
    let mut seen = HashSet::new();
    fonts
        .into_iter()
        .filter(|data| seen.insert(data.id()))
        .map(|data| data.as_slice().len() as u64)
        .sum()
}

#[derive(Clone, Debug)]
struct InstalledFace {
    family: String,
    aliases: Vec<String>,
    style: String,
    file: PathBuf,
    index: u32,
    instance: u16,
    descriptors: ProjectDescriptors,
    variable: bool,
    postscript_name: String,
}

struct ProjectFace {
    family: String,
    descriptors: ProjectDescriptors,
    data: FontBytes,
    blob: String,
}

impl InstalledFace {
    fn from_pattern(pattern: &native::Pattern<'_>) -> Option<Self> {
        let mut aliases = (0..)
            .map_while(|i| pattern.string(c"family", i))
            .map(|s| s.to_string_lossy().into_owned());
        let family = aliases.next()?;
        let style = pattern
            .string(c"style", 0)
            .map_or_else(|| "Regular".into(), |s| s.to_string_lossy().into_owned());
        let file = PathBuf::from(std::ffi::OsStr::from_bytes(
            pattern.string(c"file", 0)?.to_bytes(),
        ));
        let index = u32::try_from(pattern.integer(c"index")?).ok()?;
        let (low, high) = pattern.range(c"weight").unwrap_or((80.0, 80.0));
        let weight = (native::css_weight(low), native::css_weight(high));
        let descriptors = ProjectDescriptors {
            weight,
            stretch: pattern.range(c"width").unwrap_or((100.0, 100.0)),
            style: if pattern.integer(c"slant").unwrap_or(0) == 0 {
                ProjectStyle::Normal
            } else {
                ProjectStyle::Italic
            },
        };
        let postscript_name = pattern.string(c"postscriptname", 0).map_or_else(
            || format!("{}-{}", family.replace(' ', ""), style.replace(' ', "")),
            |name| name.to_string_lossy().into_owned(),
        );
        Some(Self {
            aliases: aliases.collect(),
            family,
            style,
            file,
            // FreeType puts the collection face in the low bits and the
            // one-based fvar instance in the high bits. read-fonts needs the
            // collection index alone.
            index: index & 0xffff,
            instance: (index >> 16) as u16,
            descriptors,
            variable: pattern.flag(c"variable"),
            postscript_name,
        })
    }

    fn coords(&self, font: &FontRef<'_>, desc: &FontDesc) -> Vec<(u32, f32)> {
        let Ok(fvar) = font.fvar() else {
            return Vec::new();
        };
        let Ok(axes) = fvar.axes() else {
            return Vec::new();
        };
        let instance = self
            .instance
            .checked_sub(1)
            .and_then(|i| fvar.instances().ok()?.get(i as usize).ok());
        axes.iter()
            .enumerate()
            .map(|(i, axis)| {
                let tag = u32::from_be_bytes(axis.axis_tag().to_be_bytes());
                let value = if self.variable && tag == WGHT {
                    desc.weight
                        .clamp(axis.min_value().to_f32(), axis.max_value().to_f32())
                } else {
                    instance
                        .as_ref()
                        .and_then(|named| named.coordinates.get(i))
                        .map(|coordinate| coordinate.get())
                        .unwrap_or(axis.default_value())
                        .to_f32()
                };
                (tag, value)
            })
            .collect()
    }
}

fn scan_fontconfig() -> Option<&'static [InstalledFace]> {
    static SCAN: OnceLock<Option<Vec<InstalledFace>>> = OnceLock::new();
    SCAN.get_or_init(|| {
        let set = native::FontSet::list()?;
        let mut faces: Vec<_> = set
            .patterns()
            .filter_map(|pattern| InstalledFace::from_pattern(&pattern))
            .collect();
        faces.sort_by(|a, b| {
            a.family
                .cmp(&b.family)
                .then_with(|| a.descriptors.weight.0.total_cmp(&b.descriptors.weight.0))
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.instance.cmp(&b.instance))
        });
        (!faces.is_empty()).then_some(faces)
    })
    .as_deref()
}

const REGULAR: FontDesc = FontDesc {
    weight: 400.0,
    italic: false,
    size: 16.0,
};

fn installed_matches<'a>(family: &str, installed: &'a [InstalledFace]) -> Vec<&'a InstalledFace> {
    let exact = |name: &str| {
        installed
            .iter()
            .filter(|f| {
                f.family.eq_ignore_ascii_case(name)
                    || f.aliases
                        .iter()
                        .any(|alias| alias.eq_ignore_ascii_case(name))
            })
            .collect::<Vec<_>>()
    };
    let direct = exact(family);
    if !direct.is_empty() {
        return direct;
    }
    let alias = match family.to_ascii_lowercase().as_str() {
        "system font" | "-apple-system" | "sf pro" => "system-ui",
        "mono" => "monospace",
        "sans-serif" | "serif" | "monospace" | "system-ui" | "arial" | "helvetica" | "times"
        | "times new roman" | "courier" | "courier new" => family,
        _ => return direct,
    };
    let Some(sorted) = native::FontSet::sort(alias, &REGULAR, None, None) else {
        return direct;
    };
    sorted
        .patterns()
        .filter_map(|p| {
            p.string(c"family", 0)
                .map(|s| s.to_string_lossy().into_owned())
        })
        .map(|name| exact(&name))
        .find(|matches| !matches.is_empty())
        .unwrap_or_default()
}

fn ranked_faces<'a>(
    mut faces: Vec<&'a InstalledFace>,
    desc: &FontDesc,
) -> impl Iterator<Item = &'a InstalledFace> {
    // A named instance carries its exact coordinates. At intermediate weights
    // a range pattern wins via CSS matching and lets us request the weight.
    faces.sort_by_key(|face| face.variable);
    let mut styles: Vec<_> = faces.iter().map(|face| face.descriptors).collect();
    std::iter::from_fn(move || {
        let best = select_face(&styles, desc)?;
        styles.remove(best);
        Some(faces.remove(best))
    })
}

fn ps_and_style(data: &[u8], index: u32, fallback: &str) -> (String, String) {
    let Ok(font) = FontRef::from_index(data, index) else {
        return (fallback.into(), "Regular".into());
    };
    let mut ps = fallback.to_string();
    let mut style = "Regular".to_string();
    if let Ok(name) = font.name() {
        for rec in name.name_record() {
            let s = rec
                .string(name.string_data())
                .map(|s| s.chars().collect::<String>())
                .unwrap_or_default();
            if s.is_empty() {
                continue;
            }
            match rec.name_id().to_u16() {
                6 => ps = s,
                2 | 17 if style == "Regular" => style = s,
                _ => {}
            }
        }
    }
    (ps, style)
}

pub struct CoreTextRegistry {
    installed: &'static [InstalledFace],
    faces: Vec<FaceInfo>,
    by_key: HashMap<String, FaceId>,
    families: HashMap<Query, FaceId>,
    family_generation: u64,
    files: HashMap<PathBuf, (FontBytes, String)>,
    blobs: HashMap<String, FontBytes>,
    project: Vec<ProjectFace>,
    sources: HashMap<String, (FontBytes, String)>,
    subsets: HashMap<(String, u32), Arc<Vec<u8>>>,
    variable: HashMap<String, Option<FaceId>>,
    manifests: HashMap<String, FallbackManifest>,
    generation: u64,
}

impl Default for CoreTextRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreTextRegistry {
    pub fn new() -> Self {
        Self::try_new().expect("fontconfig registry")
    }

    pub fn try_new() -> Option<Self> {
        Some(Self {
            installed: scan_fontconfig()?,
            faces: Vec::new(),
            by_key: HashMap::new(),
            families: HashMap::new(),
            family_generation: 0,
            files: HashMap::new(),
            blobs: HashMap::new(),
            project: Vec::new(),
            sources: HashMap::new(),
            subsets: HashMap::new(),
            variable: HashMap::new(),
            manifests: HashMap::new(),
            generation: 0,
        })
    }

    pub fn files_read(&self) -> Vec<(PathBuf, u64)> {
        let mut out: Vec<_> = self
            .files
            .iter()
            .map(|(p, (d, _))| (p.clone(), d.as_slice().len() as u64))
            .collect();
        out.sort();
        out
    }

    pub fn memory_usage(&self) -> FontMemoryUsage {
        let files: Vec<_> = self.files.values().map(|(d, _)| d.clone()).collect();
        let blobs: Vec<_> = self.blobs.values().cloned().collect();
        let sources: Vec<_> = self.sources.values().map(|(d, _)| d.clone()).collect();
        let project: Vec<_> = self.project.iter().map(|p| p.data.clone()).collect();
        let face_data: Vec<_> = self.faces.iter().map(|f| f.data.clone()).collect();
        let unique_full = unique_font_bytes(
            files
                .iter()
                .chain(blobs.iter())
                .chain(sources.iter())
                .chain(project.iter())
                .chain(face_data.iter()),
        );
        let subset_bytes = self.subsets.values().map(|s| s.len() as u64).sum::<u64>();
        FontMemoryUsage {
            files: self.files.len(),
            file_bytes: files.iter().map(|d| d.as_slice().len() as u64).sum(),
            table_fonts: 0,
            table_font_bytes: 0,
            blobs: self.blobs.len(),
            blob_bytes: blobs.iter().map(|d| d.as_slice().len() as u64).sum(),
            sources: self.sources.len(),
            source_bytes: sources.iter().map(|d| d.as_slice().len() as u64).sum(),
            project_faces: self.project.len(),
            project_face_bytes: project.iter().map(|d| d.as_slice().len() as u64).sum(),
            faces: self.faces.len(),
            face_bytes: face_data.iter().map(|d| d.as_slice().len() as u64).sum(),
            subsets: self.subsets.len(),
            subset_bytes,
            unique_full_bytes: unique_full,
            total_unique_payload_bytes: unique_full + subset_bytes,
        }
    }

    pub fn faces(&self) -> impl Iterator<Item = (FaceId, &FaceInfo)> {
        self.faces.iter().enumerate().map(|(i, f)| (i as FaceId, f))
    }
    pub fn generation(&self) -> u64 {
        self.generation.wrapping_add(crate::system_fonts::epoch())
    }

    fn file_bytes(&mut self, path: &Path) -> Option<(FontBytes, String)> {
        if let Some(f) = self.files.get(path) {
            return Some(f.clone());
        }
        let meta = std::fs::metadata(path).ok()?;
        let version = FileVersion::read(&meta);
        let file = std::fs::File::open(path).ok()?;
        let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
        let data = FontBytes::from_shared(Arc::new(map));
        let changed = (version.changed.0 as u128) * 1_000_000_000 + version.changed.1 as u128;
        let key = source_key(&path.to_string_lossy(), meta.len(), changed);
        crate::system_fonts::note_read(path, version);
        self.blobs.insert(key.clone(), data.clone());
        self.files
            .insert(path.to_path_buf(), (data.clone(), key.clone()));
        Some((data, key))
    }

    fn intern(&mut self, mut info: FaceInfo) -> FaceId {
        let key = format!(
            "{}:{}:{}:{:?}:{:?}:{}:{}:{}",
            info.blob,
            info.index,
            info.postscript_name,
            info.coords,
            info.web,
            info.custom,
            info.synthetic_bold,
            info.synthetic_italic,
        );
        if let Some(id) = self.by_key.get(&key) {
            return *id;
        }
        info.typeface_key = key.clone();
        info.fallback_key =
            (!info.postscript_name.is_empty()).then(|| info.postscript_name.clone());
        let id = self.faces.len() as FaceId;
        self.faces.push(info);
        self.by_key.insert(key, id);
        id
    }

    fn install_face(
        &mut self,
        face: &InstalledFace,
        desc: &FontDesc,
        ch: Option<char>,
    ) -> Option<FaceId> {
        let (data, blob) = self.file_bytes(&face.file)?;
        let font = FontRef::from_index(data.as_slice(), face.index).ok()?;
        if let Some(ch) = ch {
            font.cmap().ok()?.map_codepoint(u32::from(ch))?;
        }
        let coords = face.coords(&font, desc);
        let facts = FaceFacts::of(data.as_slice(), face.index);
        let (synthetic_bold, synthetic_italic) = web_synthesis(&face.descriptors, desc);
        Some(self.intern(FaceInfo {
            data,
            index: face.index,
            blob,
            coords,
            synthetic_bold,
            synthetic_italic,
            custom: false,
            web: None,
            synthesized_hyphens: [None, None],
            postscript_name: face.postscript_name.clone(),
            typeface_key: String::new(),
            fallback_key: None,
            facts,
        }))
    }

    fn installed_face(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        ranked_faces(installed_matches(family, self.installed), desc)
            .find_map(|face| self.install_face(face, desc, None))
    }

    fn custom_face(
        &mut self,
        data: FontBytes,
        blob: String,
        family: &str,
        web: Option<WebDescriptors>,
        synthetic_bold: bool,
        synthetic_italic: bool,
    ) -> FaceId {
        let (postscript_name, _) = ps_and_style(data.as_slice(), 0, family);
        let facts = FaceFacts::of(data.as_slice(), 0);
        self.intern(FaceInfo {
            data,
            index: 0,
            blob,
            coords: Vec::new(),
            synthetic_bold,
            synthetic_italic,
            custom: true,
            web,
            synthesized_hyphens: [None, None],
            postscript_name,
            typeface_key: String::new(),
            fallback_key: None,
            facts,
        })
    }

    pub fn add_project_font(
        &mut self,
        family: &str,
        data: &[u8],
        index: u32,
        descriptors: ProjectDescriptors,
    ) -> Result<(), RegistryError> {
        let clean = crate::sanitize::sanitize(data, index).ok_or(RegistryError::NotAFont)?;
        let data = FontBytes::new(clean);
        let blob = content_key(data.as_slice());
        self.blobs.insert(blob.clone(), data.clone());
        self.sources
            .insert(family.to_string(), (data.clone(), blob.clone()));
        self.project.push(ProjectFace {
            family: family.into(),
            descriptors,
            data,
            blob,
        });
        self.variable.clear();
        self.generation += 1;
        Ok(())
    }

    pub fn set_font_source(&mut self, family: &str, data: &[u8]) -> Result<(), RegistryError> {
        let clean = crate::sanitize::sanitize(data, 0).ok_or(RegistryError::NotAFont)?;
        let data = FontBytes::new(clean);
        let blob = content_key(data.as_slice());
        self.blobs.insert(blob.clone(), data.clone());
        self.sources.insert(family.into(), (data, blob));
        self.variable.clear();
        self.generation += 1;
        Ok(())
    }

    pub fn warm_fallback(&self, _face: FaceId) {}
    pub fn clear_project_fonts(&mut self) {
        self.project.clear();
        self.sources.clear();
        self.variable.clear();
        self.generation += 1;
    }

    fn project_face(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        let candidates: Vec<usize> = (0..self.project.len())
            .filter(|&i| self.project[i].family.eq_ignore_ascii_case(family))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let descriptors: Vec<_> = candidates
            .iter()
            .rev()
            .map(|&i| self.project[i].descriptors)
            .collect();
        let chosen = candidates[candidates.len() - 1 - select_face(&descriptors, desc)?];
        let (bold, italic) = web_synthesis(&self.project[chosen].descriptors, desc);
        let p = &self.project[chosen];
        let (data, blob, web) = (p.data.clone(), p.blob.clone(), p.descriptors.web());
        Some(self.custom_face(data, blob, family, Some(web), bold, italic))
    }

    /// System families without project fonts. Fontconfig's scan is shared by all registries.
    pub fn installed_family_names() -> Vec<String> {
        Self::try_new().map_or_else(Vec::new, |registry| registry.family_names())
    }

    pub fn family_names(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for f in self.installed {
            if seen.insert(f.family.to_lowercase()) {
                out.push(f.family.clone());
            }
        }
        for p in &self.project {
            if seen.insert(p.family.to_lowercase()) {
                out.push(p.family.clone());
            }
        }
        out
    }

    pub fn family_info(&mut self, family: &str) -> Option<FamilyInfo> {
        let project: Vec<_> = self
            .project
            .iter()
            .filter(|p| p.family.eq_ignore_ascii_case(family))
            .collect();
        if !project.is_empty() {
            return Some(FamilyInfo {
                name: family.into(),
                project: true,
                variable: project
                    .iter()
                    .any(|p| !crate::font::axes(p.data.as_slice(), 0).is_empty()),
                styles: project
                    .iter()
                    .map(|p| {
                        let (ps, style) = ps_and_style(p.data.as_slice(), 0, &p.family);
                        StyleInfo {
                            name: style,
                            postscript_name: ps,
                            weight: p.descriptors.weight.0,
                            italic: p.descriptors.style != ProjectStyle::Normal,
                        }
                    })
                    .collect(),
            });
        }
        let faces = installed_matches(family, self.installed);
        let name = faces.first()?.family.clone();
        let variable = faces.iter().any(|f| f.variable);
        let styles = faces
            .iter()
            .filter(|f| !f.variable)
            .map(|f| StyleInfo {
                name: f.style.clone(),
                postscript_name: f.postscript_name.clone(),
                weight: f.descriptors.weight.0,
                italic: f.descriptors.style != ProjectStyle::Normal,
            })
            .collect();
        Some(FamilyInfo {
            name,
            variable,
            project: false,
            styles,
        })
    }

    pub fn family_faces(&mut self, family: &str) -> Vec<FaceSource> {
        let project: Vec<_> = self
            .project
            .iter()
            .filter(|p| p.family.eq_ignore_ascii_case(family))
            .map(|p| {
                let (ps, _) = ps_and_style(p.data.as_slice(), 0, &p.family);
                FaceSource {
                    blob: p.blob.clone(),
                    index: 0,
                    postscript_name: ps,
                }
            })
            .collect();
        if !project.is_empty() {
            return project;
        }
        let mut seen = HashSet::new();
        installed_matches(family, self.installed)
            .into_iter()
            .filter(|f| seen.insert((&f.file, f.index)))
            .filter_map(|f| self.face_source(f))
            .collect()
    }

    fn face_source(&mut self, f: &InstalledFace) -> Option<FaceSource> {
        let (data, blob) = self.file_bytes(&f.file)?;
        FontRef::from_index(data.as_slice(), f.index).ok()?;
        // A family source is the full face. Its name should match the
        // underlying face, even if Fontconfig lists a named instance first.
        let postscript_name = if f.instance == 0 {
            f.postscript_name.clone()
        } else {
            ps_and_style(data.as_slice(), f.index, &f.postscript_name).0
        };
        Some(FaceSource {
            blob,
            index: f.index,
            postscript_name,
        })
    }

    pub fn fallback_manifest(&mut self, base_family: &str) -> FallbackManifest {
        if let Some(manifest) = self.manifests.get(base_family) {
            return manifest.clone();
        }
        let mut manifest = FallbackManifest {
            base_family: base_family.into(),
            ..Default::default()
        };
        let bases = installed_matches(base_family, self.installed);
        for base in &bases {
            self.add_manifest_face(&mut manifest, base_family, base);
        }
        for (script, language, sample) in super::MANIFEST_SAMPLES {
            let ch = sample.chars().next().expect("script sample");
            let mut families = Vec::new();
            for weight in [400.0, 700.0] {
                let desc = FontDesc { weight, ..REGULAR };
                let Some((face, _)) =
                    self.covering_face(base_family, &desc, ch, *language, None, false)
                else {
                    continue;
                };
                let family = if bases.iter().any(|f| f.family == face.family) {
                    base_family
                } else {
                    &face.family
                };
                self.add_manifest_face(&mut manifest, family, &face);
                if !families.iter().any(|name| name == family) {
                    families.push(family.to_string());
                }
            }
            let entry = ScriptFallback {
                script: script.to_string(),
                language: language.map(str::to_string),
                families,
            };
            if !entry.families.is_empty() && !manifest.scripts.contains(&entry) {
                manifest.scripts.push(entry);
            }
        }
        if let Some((face, _)) = self.covering_face("emoji", &REGULAR, '😀', None, None, true) {
            self.add_manifest_face(&mut manifest, &face.family, &face);
            manifest.emoji = Some(face.family);
        }
        if let Some(last_resort) = installed_matches("sans-serif", self.installed).first() {
            self.add_manifest_face(&mut manifest, &last_resort.family, last_resort);
            manifest.last_resort = Some(last_resort.family.clone());
        }
        self.manifests.insert(base_family.into(), manifest.clone());
        manifest
    }

    fn add_manifest_face(
        &mut self,
        manifest: &mut FallbackManifest,
        family: &str,
        face: &InstalledFace,
    ) {
        if let Some(source) = self.face_source(face) {
            let entry = ManifestFace {
                family: family.into(),
                source,
            };
            if !manifest.faces.contains(&entry) {
                manifest.faces.push(entry);
            }
        }
    }

    fn covering_face(
        &mut self,
        family: &str,
        desc: &FontDesc,
        ch: char,
        language: Option<&str>,
        primary: Option<FaceId>,
        color: bool,
    ) -> Option<(InstalledFace, FaceId)> {
        let sorted = native::FontSet::sort(family, desc, Some(ch), language)?;
        sorted
            .patterns()
            .filter(|p| p.covers(ch) && (!color || p.flag(c"color")))
            .filter_map(|p| InstalledFace::from_pattern(&p))
            .find_map(|face| {
                let id = self.install_face(&face, desc, Some(ch))?;
                let info = self.face(id);
                let distinct = primary.is_none_or(|primary| {
                    let base = self.face(primary);
                    info.blob != base.blob || info.index != base.index
                });
                (distinct && (!color || info.facts.has_color_table)).then_some((face, id))
            })
    }

    pub fn answer(
        &mut self,
        queries: &[crate::answers::Query],
    ) -> Result<crate::answers::Answers, RegistryError> {
        use crate::answers::Query;
        for q in queries {
            if let Query::Fallback { primary: id, .. }
            | Query::EmAdvance { face: id, .. }
            | Query::SbixMetric { face: id, .. } = q
                && *id as usize >= self.faces.len()
            {
                return Err(RegistryError::UnknownFace(*id));
            }
        }
        Ok(crate::answers::answer_batch(self, queries))
    }

    pub fn blob(&self, key: &str) -> Option<FontBytes> {
        self.blobs.get(key).cloned()
    }

    pub fn subset(&mut self, key: &str, index: u32) -> Result<Arc<Vec<u8>>, RegistryError> {
        if let Some(s) = self.subsets.get(&(key.into(), index)) {
            return Ok(s.clone());
        }
        let data = self
            .blobs
            .get(key)
            .ok_or_else(|| RegistryError::UnknownBlob(key.into()))?;
        let (bytes, _) =
            crate::subset::metrics_subset(data.as_slice(), index).map_err(|source| {
                RegistryError::Subset {
                    blob: key.into(),
                    index,
                    source,
                }
            })?;
        let bytes = Arc::new(bytes);
        self.subsets.insert((key.into(), index), bytes.clone());
        Ok(bytes)
    }

    pub fn whole(&self, key: &str, index: u32) -> Result<Vec<u8>, RegistryError> {
        let data = self
            .blobs
            .get(key)
            .ok_or_else(|| RegistryError::UnknownBlob(key.into()))?;
        crate::subset::whole_face(data.as_slice(), index).map_err(|source| RegistryError::Subset {
            blob: key.into(),
            index,
            source,
        })
    }
}

impl FontResolver for CoreTextRegistry {
    fn face(&self, id: FaceId) -> &FaceInfo {
        &self.faces[id as usize]
    }
    fn family(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        // One layout asks for the same family list for each glyph. Resolve
        // before sorting Fontconfig patterns or parsing the font tables again.
        let generation = self.generation();
        if self.family_generation != generation {
            self.families.clear();
            self.family_generation = generation;
        }
        let key = Query::family(family, desc);
        if let Some(&id) = self.families.get(&key) {
            return Some(id);
        }
        let id = self
            .project_face(family, desc)
            .or_else(|| self.installed_face(family, desc))?;
        // Animated sizes can otherwise retain an entry for every frame.
        if self.families.len() >= 256 {
            self.families.clear();
        }
        self.families.insert(key, id);
        Some(id)
    }
    fn standard(&mut self, desc: &FontDesc) -> Option<FaceId> {
        self.family("serif", desc)
    }
    fn fallback_for_char(
        &mut self,
        desc: &FontDesc,
        ch: u32,
        primary: FaceId,
        emoji_presentation: bool,
    ) -> Option<FaceId> {
        let ch = char::from_u32(ch)?;
        if emoji_presentation
            && let Some((_, id)) = self.covering_face("emoji", desc, ch, None, None, true)
        {
            return Some(id);
        }
        let primary = ((primary as usize) < self.faces.len()).then_some(primary);
        self.covering_face("sans-serif", desc, ch, None, primary, false)
            .map(|(_, id)| id)
    }

    fn last_resort(&mut self, desc: &FontDesc) -> Option<FaceId> {
        self.installed_face("sans-serif", desc).or_else(|| {
            self.installed
                .iter()
                .find_map(|f| self.install_face(f, desc, None))
        })
    }

    fn variable_face(&mut self, family: &str) -> Option<FaceId> {
        if let Some(v) = self.variable.get(family) {
            return *v;
        }
        let source = self.sources.get(family).cloned().or_else(|| {
            installed_matches(family, self.installed)
                .into_iter()
                .filter(|f| f.variable)
                .find_map(|f| {
                    let (data, _) = self.file_bytes(&f.file)?;
                    let bytes = crate::sanitize::sanitize(data.as_slice(), f.index)?;
                    let blob = content_key(&bytes);
                    let data = FontBytes::new(bytes);
                    self.blobs.insert(blob.clone(), data.clone());
                    Some((data, blob))
                })
        });
        let face =
            source.map(|(data, blob)| self.custom_face(data, blob, family, None, false, false));
        self.variable.insert(family.into(), face);
        face
    }
}

pub fn installed_family_axes(family: &str) -> Option<Vec<crate::font::Axis>> {
    let faces = installed_matches(family, scan_fontconfig()?);
    let face = faces
        .iter()
        .find(|f| f.variable)
        .or_else(|| faces.first())?;
    let data = std::fs::read(&face.file).ok()?;
    Some(crate::font::axes(&data, face.index))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GEIST: &[u8] = include_bytes!("../../tests/fixtures/Geist-Variable.ttf");

    #[test]
    fn a_variable_face_uses_interpolated_and_named_coordinates() {
        let font = FontRef::new(GEIST).unwrap();
        let fvar = font.fvar().unwrap();
        let mut face = InstalledFace {
            family: "Geist".into(),
            aliases: Vec::new(),
            style: "Regular".into(),
            file: PathBuf::new(),
            index: 0,
            instance: 0,
            descriptors: ProjectDescriptors::default(),
            variable: true,
            postscript_name: "Geist-Regular".into(),
        };
        assert!(
            face.coords(
                &font,
                &FontDesc {
                    weight: 475.0,
                    ..REGULAR
                }
            )
            .contains(&(WGHT, 475.0))
        );
        face.variable = false;
        face.instance = 1;
        let named = fvar.instances().unwrap().get(0).unwrap();
        let axis = fvar
            .axes()
            .unwrap()
            .iter()
            .position(|axis| axis.axis_tag().to_be_bytes() == *b"wght")
            .unwrap();
        assert!(
            face.coords(&font, &REGULAR)
                .contains(&(WGHT, named.coordinates[axis].get().to_f32()))
        );
    }

    #[test]
    fn family_lookups_follow_style_and_project_font_changes() {
        let mut registry = CoreTextRegistry::new();
        let family = "sans-serif";
        let installed = registry.family(family, &REGULAR).unwrap();
        assert!(!registry.face(installed).custom);
        registry
            .add_project_font(family, GEIST, 0, ProjectDescriptors::default())
            .unwrap();
        let project = registry.family(family, &REGULAR).unwrap();
        assert!(registry.face(project).custom);
        assert_eq!(registry.family(family, &REGULAR), Some(project));
        let italic = registry
            .family(
                family,
                &FontDesc {
                    italic: true,
                    ..REGULAR
                },
            )
            .unwrap();
        assert!(registry.face(italic).synthetic_italic);
        assert_ne!(project, italic);
        registry.clear_project_fonts();
        assert_eq!(registry.family(family, &REGULAR), Some(installed));
    }

    #[test]
    fn character_fallback_requires_glyph_coverage() {
        let mut registry = CoreTextRegistry::new();
        registry.set_font_source("Geist Test", GEIST).unwrap();
        let primary = registry.variable_face("Geist Test").unwrap();
        assert!(
            registry
                .fallback_for_char(&REGULAR, 0x10ffff, primary, true)
                .is_none()
        );
        let fallback = registry
            .fallback_for_char(&REGULAR, 'A'.into(), primary, false)
            .unwrap();
        let face = registry.face(fallback);
        assert!(!face.custom);
        let font = FontRef::from_index(face.data.as_slice(), face.index).unwrap();
        assert!(font.cmap().unwrap().map_codepoint('A').is_some());
        registry.clear_project_fonts();
        assert!(registry.variable_face("Geist Test").is_none());
    }
}
