use crate::crypto::CryptoStore;
use crate::fontmap::FontMapStore;
use crate::services::{ChapterService, CommentService, WebClient};
use crate::sign::DeviceManager;
use anyhow::Result;
use std::sync::Arc;

pub struct AppState {
    pub web: WebClient,
    pub chapter: ChapterService,
    pub comments: CommentService,
    pub crypto: Arc<CryptoStore>,
    pub fonts: Arc<FontMapStore>,
}

impl AppState {
    pub fn new() -> Result<Self> {
        let crypto = Arc::new(CryptoStore::new());
        let fonts = Arc::new(FontMapStore::new());
        let web = WebClient::with_fonts(fonts.clone())?;
        let chapter = ChapterService::new(web.clone(), crypto.clone())?;
        let comment_http = reqwest::Client::builder()
            .user_agent("com.dragon.read/73733")
            .timeout(std::time::Duration::from_secs(30))
            .gzip(true)
            .build()?;
        let device = DeviceManager::new(comment_http.clone());
        let comments = CommentService::new(comment_http, device);
        Ok(Self {
            web,
            chapter,
            comments,
            crypto,
            fonts,
        })
    }
}
