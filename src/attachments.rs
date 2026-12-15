//! What the user attached to the next message (docs/CEF_C7_CONTEXT.md): the
//! text of tabs and of selections, each with its source, and whether the tab
//! still shows the document the text was read from; and the files the user
//! uploaded, as text or as images (docs/CEF_C11_FILES.md). This module
//! performs no I/O; `shell_core` asks the engine and feeds the answers in.

use crate::{
    browser_tabs::TabId,
    ai::{ImageInput, PageContext, MAX_CONTEXT_ITEMS, MAX_CONTEXT_TOTAL_CHARS},
    ai_workspace::MessageAttachment,
    file_attach::{ImageData, ImageFile, ImageFormat, TextFile, MAX_IMAGES, TOO_MANY_IMAGES},
    page_context::ContextKind,
    send_queue,
};
#[cfg(test)]
use crate::{browser_tabs::TabsSnapshot, page_context::PageSnapshot};
use serde::Serialize;

/// Most tabs offered by `ai_list_tabs`.
#[cfg(test)]
pub(crate) const MAX_TAB_CHOICES: usize = 50;
const MAX_CHOICE_TITLE_CHARS: usize = 200;

/// Why an attachment no longer matches its tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(crate) enum StaleReason {
    /// The tab was closed.
    Closed,
    /// The tab shows another document (not a same-document navigation).
    Navigated,
}

/// One item of `ai.context`.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Attachment {
    pub kind: ContextKind,
    /// The tab the text was read from; `null` for an uploaded file.
    pub tab_id: Option<TabId>,
    /// The title of the page, or the name of the file.
    pub title: String,
    /// The address of the page; `null` for an uploaded file.
    pub url: Option<String>,
    /// The text as it was when it was attached; it never changes afterwards.
    /// Empty for an image.
    pub text: String,
    pub truncated: bool,
    pub stale: bool,
    pub stale_reason: Option<StaleReason>,
    pub chars: usize,
    /// `bytes`, `width`, `height` and `mime` of an image; nothing for
    /// everything else.
    #[serde(flatten)]
    pub image: Option<AttachedImage>,
    /// `EngineTab::document_epoch` of the document the text was read from.
    #[serde(skip)]
    #[allow(dead_code)]
    document_epoch: u64,
}

/// What an image item of `ai.context` adds. The image itself stays in the
/// core: the state never carries it.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct AttachedImage {
    pub bytes: usize,
    pub width: u32,
    pub height: u32,
    pub mime: ImageFormat,
    #[serde(skip)]
    data: ImageData,
}

/// The attachments in the order they were attached. Serialized as the array
/// `ai.context`.
#[derive(Default, Serialize)]
#[serde(transparent)]
pub(crate) struct Attachments(Vec<Attachment>);

impl Attachments {
    /// Adds what was read from `tab`. The same tab and kind again replaces
    /// the earlier item in place. Over a limit nothing changes.
    #[cfg(test)]
    pub(crate) fn add(
        &mut self,
        kind: ContextKind,
        tab: TabId,
        document_epoch: u64,
        snapshot: PageSnapshot,
    ) -> Result<(), String> {
        let chars = snapshot.text.chars().count();
        let existing = self
            .0
            .iter()
            .position(|item| item.tab_id == Some(tab) && item.kind == kind);
        self.room(existing, chars)?;
        let item = Attachment {
            kind,
            tab_id: Some(tab),
            title: snapshot.title,
            url: Some(snapshot.url),
            text: snapshot.text,
            truncated: snapshot.truncated,
            stale: false,
            stale_reason: None,
            chars,
            image: None,
            document_epoch,
        };
        match existing {
            Some(index) => self.0[index] = item,
            None => self.0.push(item),
        }
        Ok(())
    }

    /// Whether an item of `chars` characters fits, as a new item or in the
    /// place of the item at `replaced`.
    fn room(&self, replaced: Option<usize>, chars: usize) -> Result<(), String> {
        if replaced.is_none() && self.0.len() >= MAX_CONTEXT_ITEMS {
            return Err(format!(
                "첨부는 {MAX_CONTEXT_ITEMS}개까지 할 수 있습니다. 필요 없는 첨부를 지운 뒤 다시 시도하세요."
            ));
        }
        let replaced = replaced.map_or(0, |index| self.0[index].chars);
        if self.total_chars() - replaced + chars > MAX_CONTEXT_TOTAL_CHARS {
            return Err(
                "첨부 전체가 60,000자를 넘습니다. 필요 없는 첨부를 지운 뒤 다시 시도하세요.".into(),
            );
        }
        Ok(())
    }

    /// What an uploaded file starts as: it has no tab, so it never goes
    /// stale.
    fn uploaded(kind: ContextKind, name: String) -> Attachment {
        Attachment {
            kind,
            tab_id: None,
            title: name,
            url: None,
            text: String::new(),
            truncated: false,
            stale: false,
            stale_reason: None,
            chars: 0,
            image: None,
            document_epoch: 0,
        }
    }

    /// Adds the text of an uploaded file. It counts against the same limits
    /// as the text of a tab. Over a limit nothing changes.
    pub(crate) fn add_file(&mut self, file: TextFile) -> Result<(), String> {
        let chars = file.text.chars().count();
        self.room(None, chars)?;
        self.0.push(Attachment {
            text: file.text,
            truncated: file.truncated,
            chars,
            ..Self::uploaded(ContextKind::File, file.name)
        });
        Ok(())
    }

    /// Adds an uploaded image. It has no characters and counts as one of
    /// the five items; three images at most.
    pub(crate) fn add_image(&mut self, file: ImageFile) -> Result<(), String> {
        if self.image_count() >= MAX_IMAGES {
            return Err(TOO_MANY_IMAGES.into());
        }
        self.room(None, 0)?;
        self.0.push(Attachment {
            image: Some(AttachedImage {
                bytes: file.data.len(),
                width: file.width,
                height: file.height,
                mime: file.format,
                data: file.data,
            }),
            ..Self::uploaded(ContextKind::Image, file.name)
        });
        Ok(())
    }

    pub(crate) fn image_count(&self) -> usize {
        self.0.iter().filter(|item| item.image.is_some()).count()
    }

    pub(crate) fn detach(&mut self, index: usize) -> Result<(), String> {
        if index >= self.0.len() {
            return Err("지울 첨부를 찾을 수 없습니다.".into());
        }
        self.0.remove(index);
        Ok(())
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn total_chars(&self) -> usize {
        self.0.iter().map(|item| item.chars).sum()
    }

    /// Whether an item could still become stale: one that was read from a
    /// tab.
    #[cfg(test)]
    pub(crate) fn has_live(&self) -> bool {
        self.0
            .iter()
            .any(|item| !item.stale && item.tab_id.is_some())
    }

    #[cfg(test)]
    fn mark(&mut self, reason: StaleReason, stale: impl Fn(&Attachment) -> bool) {
        for item in &mut self.0 {
            if !item.stale && stale(item) {
                item.stale = true;
                item.stale_reason = Some(reason);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn tab_closed(&mut self, tab: TabId) {
        self.mark(StaleReason::Closed, |item| item.tab_id == Some(tab));
    }

    /// A tab inventory arrived: an item whose tab shows another document is
    /// stale. A tab missing from the inventory is left to
    /// [`Self::tab_closed`]: an engine that could not ask a tab reports less.
    #[cfg(test)]
    pub(crate) fn tabs_seen(&mut self, snapshot: &TabsSnapshot) {
        self.mark(StaleReason::Navigated, |item| {
            snapshot.tabs.iter().any(|tab| {
                Some(tab.tab_id) == item.tab_id && tab.document_epoch != item.document_epoch
            })
        });
    }

    /// The text attachments as the provider request carries them.
    pub(crate) fn contexts(&self) -> Vec<PageContext> {
        self.0
            .iter()
            .filter(|item| item.image.is_none())
            .map(|item| PageContext {
                kind: item.kind,
                title: item.title.clone(),
                url: item.url.clone().unwrap_or_default(),
                text: item.text.clone(),
            })
            .collect()
    }

    /// The images as the provider request carries them.
    pub(crate) fn images(&self) -> Vec<ImageInput> {
        self.0
            .iter()
            .filter_map(|item| {
                let image = item.image.as_ref()?;
                Some(ImageInput {
                    name: item.title.clone(),
                    format: image.mime,
                    width: image.width,
                    height: image.height,
                    data: image.data.clone(),
                })
            })
            .collect()
    }

    /// The sources stored with the sent user message, without the text and
    /// without the images.
    pub(crate) fn sources(&self) -> Vec<MessageAttachment> {
        self.0
            .iter()
            .map(|item| MessageAttachment {
                kind: item.kind,
                title: item.title.clone(),
                url: item.url.clone().unwrap_or_default(),
                stale: item.stale,
                chars: item.chars,
                bytes: item.image.as_ref().map_or(0, |image| image.bytes),
                width: item.image.as_ref().map_or(0, |image| image.width),
                height: item.image.as_ref().map_or(0, |image| image.height),
            })
            .collect()
    }

    /// The attachments as a queued message keeps them: with their text and
    /// with the bytes of their images (docs/CEF_C10_QUEUE.md).
    pub(crate) fn queued(&self) -> Vec<send_queue::Attachment> {
        self.0
            .iter()
            .map(|item| send_queue::Attachment {
                kind: item.kind,
                title: item.title.clone(),
                url: item.url.clone().unwrap_or_default(),
                text: item.text.clone(),
                stale: item.stale,
                chars: item.chars,
                image: item.image.as_ref().map(|image| send_queue::Image {
                    mime: image.mime,
                    width: image.width,
                    height: image.height,
                    data: image.data.clone(),
                }),
            })
            .collect()
    }
}

/// One item of `ai.tab_choices`.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct TabChoice {
    pub tab_id: TabId,
    pub title: String,
    pub url: String,
    /// The current tab (docs/CEF_C2_AGENT.md, "현재 탭").
    pub active: bool,
}

/// The canonical form of an HTTP(S) page address, or `None`.
#[cfg(test)]
pub(crate) fn web_url(input: &str) -> Option<String> {
    crate::agent_contract::check_http_url(input).ok()?;
    url::Url::parse(input).ok().map(|url| url.to_string())
}

/// A tab title as one bounded line without control characters.
pub(crate) fn clean_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_CHOICE_TITLE_CHARS)
        .collect()
}

/// The tabs whose text can be attached: HTTP(S) pages only, which leaves out
/// Naru's own pages, in the engine's order.
#[cfg(test)]
pub(crate) fn tab_choices(snapshot: &TabsSnapshot) -> Vec<TabChoice> {
    snapshot
        .tabs
        .iter()
        .filter_map(|tab| {
            Some(TabChoice {
                tab_id: tab.tab_id,
                title: clean_title(&tab.title),
                url: web_url(&tab.url)?,
                active: snapshot.active == Some(tab.tab_id),
            })
        })
        .take(MAX_TAB_CHOICES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_tabs::EngineTab;

    fn snapshot(url: &str, text: &str) -> PageSnapshot {
        PageSnapshot {
            title: "제목".into(),
            url: url.into(),
            text: text.into(),
            truncated: false,
        }
    }

    fn tab(tab_id: TabId, url: &str, document_epoch: u64) -> EngineTab {
        EngineTab {
            tab_id,
            url: url.into(),
            title: format!(" 탭\u{0}\n {tab_id} "),
            loading: false,
            loader_id: None,
            document_epoch,
            http_status: None,
        }
    }

    fn order(list: &Attachments) -> Vec<(TabId, ContextKind, &str)> {
        list.0
            .iter()
            .map(|item| (item.tab_id.unwrap(), item.kind, item.text.as_str()))
            .collect()
    }

    #[test]
    fn items_keep_their_order_and_the_same_tab_and_kind_is_replaced() {
        let mut list = Attachments::default();
        let page = ContextKind::Page;
        list.add(page, 1, 1, snapshot("https://a.test/", "가"))
            .unwrap();
        list.add(page, 2, 1, snapshot("https://b.test/", "나다"))
            .unwrap();
        list.add(
            ContextKind::Selection,
            1,
            1,
            snapshot("https://a.test/", "라"),
        )
        .unwrap();
        list.tabs_seen(&TabsSnapshot {
            tabs: vec![tab(1, "https://a.test/2", 2)],
            active: None,
        });
        assert!(list.0[0].stale && list.0[2].stale && !list.0[1].stale);
        // Reading the tab again replaces its item in place and is fresh.
        list.add(page, 1, 2, snapshot("https://a.test/2", "마바사"))
            .unwrap();
        assert_eq!(
            order(&list),
            [
                (1, page, "마바사"),
                (2, page, "나다"),
                (1, ContextKind::Selection, "라")
            ]
        );
        assert!(!list.0[0].stale && list.0[0].stale_reason.is_none());
        assert_eq!(list.0[0].url.as_deref(), Some("https://a.test/2"));
        assert_eq!(list.total_chars(), 6);
        assert!(list.detach(3).is_err());
        list.detach(1).unwrap();
        assert_eq!(list.0.len(), 2);
        assert_eq!(list.total_chars(), 4);
    }

    #[test]
    fn five_items_and_sixty_thousand_characters_are_the_limits() {
        let mut list = Attachments::default();
        let page = ContextKind::Page;
        for tab in 1..=5 {
            list.add(page, tab, 1, snapshot("https://a.test/", "x"))
                .unwrap();
        }
        let error = list
            .add(page, 6, 1, snapshot("https://a.test/", "x"))
            .unwrap_err();
        assert!(error.starts_with("첨부는 5개까지"), "{error}");
        // Replacing one of the five is not a sixth.
        list.add(page, 5, 1, snapshot("https://a.test/", "y"))
            .unwrap();
        assert_eq!(list.0.len(), 5);

        list.clear();
        let long = "가".repeat(24_000);
        list.add(page, 1, 1, snapshot("https://a.test/", &long))
            .unwrap();
        list.add(page, 2, 1, snapshot("https://a.test/", &long))
            .unwrap();
        let error = list
            .add(
                page,
                3,
                1,
                snapshot("https://a.test/", &"가".repeat(12_001)),
            )
            .unwrap_err();
        assert!(error.starts_with("첨부 전체가 60,000자"), "{error}");
        assert_eq!((list.0.len(), list.total_chars()), (2, 48_000));
        list.add(
            page,
            3,
            1,
            snapshot("https://a.test/", &"가".repeat(12_000)),
        )
        .unwrap();
        assert_eq!(list.total_chars(), 60_000);
        // The replaced text does not count against its replacement.
        list.add(
            page,
            3,
            1,
            snapshot("https://a.test/", &"나".repeat(12_000)),
        )
        .unwrap();
        assert!(list
            .add(
                page,
                3,
                1,
                snapshot("https://a.test/", &"나".repeat(12_001))
            )
            .is_err());
        assert_eq!(list.0[2].text, "나".repeat(12_000));
    }

    #[test]
    fn closing_and_another_document_make_stale_and_nothing_else_does() {
        let mut list = Attachments::default();
        for tab in 1..=3 {
            list.add(
                ContextKind::Page,
                tab,
                4,
                snapshot("https://a.test/", "본문"),
            )
            .unwrap();
        }
        // The same document under another address (fragment, history API),
        // and an inventory without the tab.
        list.tabs_seen(&TabsSnapshot {
            tabs: vec![
                tab(1, "https://a.test/#part", 4),
                tab(9, "https://z.test/", 1),
            ],
            active: None,
        });
        list.tab_closed(9);
        assert!(list.0.iter().all(|item| !item.stale));
        assert!(list.has_live());

        list.tabs_seen(&TabsSnapshot {
            tabs: vec![tab(1, "https://b.test/", 5), tab(2, "https://a.test/", 4)],
            active: None,
        });
        list.tab_closed(3);
        let reasons: Vec<_> = list.0.iter().map(|item| item.stale_reason).collect();
        assert_eq!(
            reasons,
            [
                Some(StaleReason::Navigated),
                None,
                Some(StaleReason::Closed)
            ]
        );
        // The first reason stays, and so does the text.
        list.tab_closed(1);
        assert_eq!(list.0[0].stale_reason, Some(StaleReason::Navigated));
        assert_eq!(list.0[0].text, "본문");
        let sources = list.sources();
        assert_eq!(
            sources.iter().map(|item| item.stale).collect::<Vec<_>>(),
            [true, false, true]
        );
        assert_eq!(sources[0].chars, 2);
        assert_eq!(list.contexts().len(), 3);
        list.tab_closed(2);
        assert!(!list.has_live());
    }

    fn text_file(name: &str, text: &str) -> TextFile {
        TextFile {
            name: name.into(),
            text: text.into(),
            truncated: false,
        }
    }

    fn image_file(name: &str, bytes: Vec<u8>) -> ImageFile {
        let (format, width, height) = crate::file_attach::image_info(&bytes).unwrap();
        ImageFile {
            name: name.into(),
            format,
            width,
            height,
            data: ImageData::new(bytes),
        }
    }

    #[test]
    fn files_and_images_are_items_without_a_tab_and_images_are_not_in_the_state() {
        use crate::file_attach::samples;
        let mut list = Attachments::default();
        list.add(ContextKind::Page, 1, 1, snapshot("https://a.test/", "쪽"))
            .unwrap();
        list.add_file(TextFile {
            truncated: true,
            ..text_file("메모.md", "파일 본문")
        })
        .unwrap();
        let png = samples::png(640, 480);
        list.add_image(image_file("화면.png", png.clone())).unwrap();
        // The same name again is another item: a file has no tab to replace.
        list.add_file(text_file("메모.md", "다른 본문")).unwrap();

        let state = serde_json::to_value(&list).unwrap();
        assert_eq!(
            state[1],
            serde_json::json!({"kind": "file", "tab_id": null, "title": "메모.md",
                "url": null, "text": "파일 본문", "truncated": true, "stale": false,
                "stale_reason": null, "chars": 5})
        );
        assert_eq!(
            state[2],
            serde_json::json!({"kind": "image", "tab_id": null, "title": "화면.png",
                "url": null, "text": "", "truncated": false, "stale": false,
                "stale_reason": null, "chars": 0, "bytes": png.len(), "width": 640,
                "height": 480, "mime": "image/png"})
        );
        // A page item is what it was before files existed.
        assert_eq!(
            state[0],
            serde_json::json!({"kind": "page", "tab_id": 1, "title": "제목",
                "url": "https://a.test/", "text": "쪽", "truncated": false,
                "stale": false, "stale_reason": null, "chars": 1})
        );
        assert_eq!(list.total_chars(), 11);
        assert_eq!(list.image_count(), 1);

        // The request gets the text and the images apart; the message and
        // the queue get every item in its place.
        let contexts = list.contexts();
        assert_eq!(
            contexts
                .iter()
                .map(|context| (context.kind, context.title.as_str(), context.url.as_str()))
                .collect::<Vec<_>>(),
            [
                (ContextKind::Page, "제목", "https://a.test/"),
                (ContextKind::File, "메모.md", ""),
                (ContextKind::File, "메모.md", ""),
            ]
        );
        let images = list.images();
        assert_eq!(images.len(), 1);
        assert_eq!(
            (
                images[0].name.as_str(),
                images[0].format,
                images[0].width,
                images[0].height
            ),
            ("화면.png", ImageFormat::Png, 640, 480)
        );
        assert_eq!(images[0].data.bytes(), png);
        assert_eq!(
            serde_json::to_value(list.sources()).unwrap(),
            serde_json::json!([
                {"kind": "page", "title": "제목", "url": "https://a.test/",
                    "stale": false, "chars": 1},
                {"kind": "file", "title": "메모.md", "chars": 5},
                {"kind": "image", "title": "화면.png", "bytes": png.len(),
                    "width": 640, "height": 480},
                {"kind": "file", "title": "메모.md", "chars": 5},
            ])
        );
        let queued = list.queued();
        assert_eq!(queued.len(), 4);
        assert_eq!(queued[1].text, "파일 본문");
        assert_eq!(queued[2].image.as_ref().unwrap().data.bytes(), png);
        assert!(queued[0].image.is_none() && queued[3].image.is_none());

        // Only what was read from a tab can go stale.
        list.tabs_seen(&TabsSnapshot {
            tabs: vec![tab(1, "https://b.test/", 2)],
            active: None,
        });
        assert!(list.0[0].stale);
        assert!(list.0[1..].iter().all(|item| !item.stale));
        assert!(!list.has_live());
        list.detach(2).unwrap();
        assert_eq!(list.image_count(), 0);
    }

    #[test]
    fn files_and_images_share_the_five_items_and_sixty_thousand_characters() {
        use crate::file_attach::samples;
        let mut list = Attachments::default();
        for name in ["a.png", "b.png", "c.png"] {
            list.add_image(image_file(name, samples::png(2, 2)))
                .unwrap();
        }
        assert_eq!(
            list.add_image(image_file("d.png", samples::png(2, 2)))
                .unwrap_err(),
            TOO_MANY_IMAGES
        );
        list.add_file(text_file("a.txt", "x")).unwrap();
        list.add(ContextKind::Page, 1, 1, snapshot("https://a.test/", "x"))
            .unwrap();
        // Five items, whatever they are.
        let error = list.add_file(text_file("b.txt", "x")).unwrap_err();
        assert!(error.starts_with("첨부는 5개까지"), "{error}");
        list.detach(0).unwrap();
        list.add(ContextKind::Page, 2, 1, snapshot("https://a.test/", "x"))
            .unwrap();
        let error = list
            .add_image(image_file("d.png", samples::png(2, 2)))
            .unwrap_err();
        assert!(error.starts_with("첨부는 5개까지"), "{error}");
        assert_eq!((list.0.len(), list.image_count()), (5, 2));

        list.clear();
        let long = "가".repeat(24_000);
        list.add_file(text_file("a.txt", &long)).unwrap();
        list.add(ContextKind::Page, 1, 1, snapshot("https://a.test/", &long))
            .unwrap();
        let error = list
            .add_file(text_file("b.txt", &"가".repeat(12_001)))
            .unwrap_err();
        assert!(error.starts_with("첨부 전체가 60,000자"), "{error}");
        list.add_file(text_file("b.txt", &"가".repeat(12_000)))
            .unwrap();
        // An image has no characters: it still fits.
        list.add_image(image_file("a.png", samples::png(2, 2)))
            .unwrap();
        assert_eq!((list.0.len(), list.total_chars()), (4, 60_000));
    }

    #[test]
    fn tab_choices_are_web_pages_with_clean_titles() {
        let mut tabs = vec![
            tab(1, "https://a.test/path", 1),
            tab(2, "chrome-extension://abc/chat.html", 1),
            tab(3, "about:blank", 1),
            tab(4, "https://user:secret@b.test/", 1),
            tab(5, "http://c.test", 1),
        ];
        tabs.extend((10..80).map(|id| tab(id, "https://many.test/", 1)));
        let choices = tab_choices(&TabsSnapshot {
            tabs,
            active: Some(5),
        });
        assert_eq!(choices.len(), MAX_TAB_CHOICES);
        assert_eq!(
            serde_json::to_value(&choices[..2]).unwrap(),
            serde_json::json!([
                {"tab_id": 1, "title": "탭 1", "url": "https://a.test/path", "active": false},
                {"tab_id": 5, "title": "탭 5", "url": "http://c.test/", "active": true},
            ])
        );
        assert_eq!(clean_title(&"가".repeat(300)).chars().count(), 200);
    }
}
