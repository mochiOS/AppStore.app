use super::*;
use std::collections::VecDeque;

enum Asset {
    Icon(String),
    Listing(CatalogRelease),
    Screenshot(String),
}

struct Job {
    url: String,
    asset: Asset,
}

#[derive(Default)]
pub(super) struct Queue {
    jobs: VecDeque<Job>,
    active: Option<(u64, Job)>,
    current: Option<String>,
    pixels: usize,
}

fn segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(super) fn prefix(release: &CatalogRelease) -> String {
    format!("/{}/{}/", release.bundle_id, release.release_id)
}

fn screenshots(bytes: &[u8], release: &CatalogRelease) -> Vec<String> {
    let Ok(data) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return vec![];
    };
    if data["release_id"] != release.release_id
        || data["bundle_id"] != release.bundle_id
        || data["version"] != release.version
    {
        return vec![];
    }
    let Some(assets) = data["assets"].as_array() else {
        return vec![];
    };
    data["fields"]["screenshots"]
        .as_array()
        .into_iter()
        .flatten()
        .take(10)
        .filter_map(|s| s["asset_id"].as_str())
        .filter(|id| {
            segment(id)
                && assets
                    .iter()
                    .any(|a| a["asset_id"] == *id && a["kind"] == "screenshot")
        })
        .map(String::from)
        .collect()
}

fn api_base() -> String {
    #[cfg(not(target_os = "mochios"))]
    if api::local_catalog().is_some() {
        return "https://preview.invalid/api/v1".into();
    }
    #[cfg(not(target_os = "mochios"))]
    if let Ok(url) = std::env::var("APPSTORE_API_BASE_URL") {
        return url.trim_end_matches('/').to_string();
    }
    option_env!("APPSTORE_API_BASE_URL").unwrap_or(catalog::PRODUCTION_API_BASE_URL).to_owned()
}

fn icon_url(bundle: &str, raw: &str) -> Option<String> {
    let base = api_base();
    let origin = base.strip_suffix("/api/v1")?;
    let path = raw.strip_prefix(origin).unwrap_or(raw);
    let parts: Vec<_> = path.strip_prefix("/api/v1/apps/")?.split('/').collect();
    match parts.as_slice() {
        [id, "releases", release, "listing", "assets", asset]
            if *id == bundle && segment(id) && segment(release) && segment(asset) =>
        {
            Some(format!("{origin}{path}"))
        }
        _ => None,
    }
}

impl Queue {
    pub(super) fn catalog(&mut self, store: &Storefront, images: &State<Vec<LoadedIcon>>) {
        let mut seen = HashSet::new();
        for app in store.sections.iter().flat_map(|s| &s.apps) {
            if let Some(url) = app
                .icon
                .as_deref()
                .and_then(|v| icon_url(&app.bundle_id, v))
                && seen.insert(&app.bundle_id)
            {
                self.jobs.push_back(Job {
                    url,
                    asset: Asset::Icon(app.bundle_id.clone()),
                });
            }
        }
        self.pump(images);
    }

    pub(super) fn listing(&mut self, release: CatalogRelease, images: &State<Vec<LoadedIcon>>) {
        if !segment(&release.bundle_id) || !segment(&release.release_id) {
            return;
        }
        let key = prefix(&release);
        if self.current.as_ref() == Some(&key)
            && images.get().iter().any(|i| i.bundle_id.starts_with(&key))
        {
            return;
        }
        self.current = Some(key);
        self.jobs.retain(|j| matches!(j.asset, Asset::Icon(_)));
        images.update(|v| v.retain(|i| !i.bundle_id.starts_with('/')));
        self.pixels = 0;
        let base = api_base();
        let url = format!(
            "{}/apps/{}/releases/{}/listing",
            base.trim_end_matches('/'),
            release.bundle_id,
            release.release_id
        );
        self.jobs.push_front(Job {
            url,
            asset: Asset::Listing(release),
        });
        self.pump(images);
    }

    // Reserve network capacity for user actions. Even a failed decode advances the queue.
    fn pump(&mut self, images: &State<Vec<LoadedIcon>>) {
        while self.active.is_none() {
            let Some(job) = self.jobs.pop_front() else {
                break;
            };
            let id = next_request_id(0x4943_4f4e_0000_0000);
            match api::start_icon_request(id, &job.url) {
                Ok(DataRequest::Pending) => self.active = Some((id, job)),
                Ok(DataRequest::Ready(bytes)) => self.accept(job, bytes, images),
                Err(_) => continue,
            }
        }
    }

    pub(super) fn handle(
        &mut self,
        id: u64,
        message: &[u8],
        images: &State<Vec<LoadedIcon>>,
    ) -> bool {
        if !self.active.as_ref().is_some_and(|a| a.0 == id) {
            return false;
        }
        let (_, job) = self.active.take().unwrap();
        let listing = matches!(job.asset, Asset::Listing(_));
        if let Some((_, Ok(bytes))) = api::finish_media_request(message, listing) {
            self.accept(job, bytes, images);
        }
        self.pump(images);
        true
    }

    fn accept(&mut self, job: Job, bytes: Vec<u8>, images: &State<Vec<LoadedIcon>>) {
        let (bundle_id, image) = match job.asset {
            Asset::Icon(id) => {
                let Some(icon) = decode_icon(&bytes) else {
                    return;
                };
                (id, icon)
            }
            Asset::Listing(r) => {
                let key = prefix(&r);
                if self.current.as_ref() != Some(&key) {
                    return;
                }
                for (index, id) in screenshots(&bytes, &r).into_iter().enumerate().rev() {
                    self.jobs.push_front(Job {
                        url: format!("{}/assets/{id}", job.url),
                        asset: Asset::Screenshot(format!("{key}{index}")),
                    });
                }
                return;
            }
            Asset::Screenshot(id) => {
                if !self.current.as_ref().is_some_and(|k| id.starts_with(k)) {
                    return;
                }
                let Ok(img) = ImageData::decode(&bytes) else {
                    return;
                };
                let pixels = (img.width() as usize).saturating_mul(img.height() as usize);
                if pixels > 12_000_000 - self.pixels {
                    return;
                }
                self.pixels += pixels;
                (id, img)
            }
        };
        images.update(|v| v.push(LoadedIcon { bundle_id, image }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icon_path_is_same_origin_and_bound_to_bundle() {
        let path = "/api/v1/apps/org.test/releases/rel-1/listing/assets/image";
        assert!(icon_url("org.test", path).is_some());
        assert!(icon_url("other", path).is_none());
        assert!(icon_url("org.test", &format!("https://other.invalid{path}")).is_none());
        assert!(icon_url("org.test", &path.replace("rel-1", "..")).is_none());
    }

    #[test]
    fn screenshots_are_bound_to_the_release_and_asset_kind() {
        let release: CatalogRelease = serde_json::from_str(
            r#"{"bundle_id":"com.app","release_id":"rel","version":"1","size":5,"sha256":"x"}"#,
        )
        .unwrap();
        let data = r#"{"bundle_id":"com.app","release_id":"rel","version":"1",
            "fields":{"screenshots":[{"asset_id":"b"},{"asset_id":"icon"},{"asset_id":"../bad"},{"asset_id":"a"}]},
            "assets":[{"asset_id":"a","kind":"screenshot"},{"asset_id":"b","kind":"screenshot"},
            {"asset_id":"icon","kind":"icon"},{"asset_id":"../bad","kind":"screenshot"}]}"#;
        assert_eq!(screenshots(data.as_bytes(), &release), ["b", "a"]);
        assert!(screenshots(data.replace("rel\"", "other\"").as_bytes(), &release).is_empty());
    }
}
