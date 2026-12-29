//! Load custom emoji for the messages on screen.
use super::*;
use crate::{
    actions::{EmojiImage, EmojiSource, Meta},
    chat::Message,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

// At 96 x 96 x 4 bytes each, 512 emoji fit in 18 MiB of pixel data.
const CAPACITY: usize = 512;
const MAX_LOADING: usize = 3;
// A message can name any number of emoji. Leave the rest as text.
const PER_MESSAGE: usize = 64;
const RETRY: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
pub(super) struct Emojis {
    pending: HashMap<EmojiImage, Task<()>>,
    cache: HashMap<EmojiImage, Loaded>,
}

struct Loaded {
    at: Instant,
    picture: Option<Arc<RenderImage>>,
}

impl Emojis {
    pub(super) fn picture(&self, key: &EmojiImage) -> Option<&Arc<RenderImage>> {
        self.cache.get(key)?.picture.as_ref()
    }

    fn wants(&self, key: &EmojiImage) -> bool {
        !self.pending.contains_key(key)
            && self
                .cache
                .get(key)
                .is_none_or(|e| e.picture.is_none() && e.at.elapsed() >= RETRY)
    }

    pub(super) fn remember(
        &mut self,
        key: EmojiImage,
        picture: Option<Arc<RenderImage>>,
        cx: &mut App,
    ) {
        if self.cache.len() >= CAPACITY
            && !self.cache.contains_key(&key)
            && let Some(oldest) = self
                .cache
                .iter()
                .min_by_key(|(_, e)| e.at)
                .map(|(key, _)| key.clone())
        {
            self.discard(&oldest, cx);
        }
        self.discard(&key, cx);
        let at = Instant::now();
        self.cache.insert(key, Loaded { at, picture });
    }

    fn discard(&mut self, key: &EmojiImage, cx: &mut App) {
        if let Some(image) = self.cache.remove(key).and_then(|e| e.picture) {
            cx.drop_image(image, None);
        }
    }
}

/// What to draw in place of a custom emoji's name.
pub(super) enum Glyph<'a> {
    Picture(&'a EmojiImage, &'a Arc<RenderImage>),
    Text(&'a str),
}

impl Inbox {
    /// Return None for names Keybase didn't resolve and images not yet loaded.
    pub(super) fn custom_emoji<'a>(&'a self, meta: &'a Meta, alias: &str) -> Option<Glyph<'a>> {
        match meta.emoji(alias)? {
            EmojiSource::Stock(code) => Some(Glyph::Text(reactions::glyph(code))),
            EmojiSource::Image(key) if self.settings.images => {
                Some(Glyph::Picture(key, self.emojis.picture(key)?))
            }
            EmojiSource::Image(_) => None,
        }
    }

    /// An invisible element that loads this message's emoji once it is on screen.
    pub(super) fn emoji_loader(&self, msg: &Message, cx: &Context<Self>) -> Option<Canvas<()>> {
        if !self.settings.images || self.backend.is_none() {
            return None;
        }
        let wanted: Vec<_> = msg
            .meta
            .emojis
            .iter()
            .take(PER_MESSAGE)
            .filter_map(|e| match &e.source {
                EmojiSource::Image(key) if self.emojis.wants(key) => Some(key.clone()),
                _ => None,
            })
            .collect();
        (!wanted.is_empty()).then(|| {
            on_visible(cx, move |s, cx| {
                for key in wanted {
                    s.request_emoji(key, cx);
                }
            })
            .absolute()
            .size_full()
        })
    }

    fn request_emoji(&mut self, key: EmojiImage, cx: &mut Context<Self>) {
        let Some(Backend(path)) = &self.backend else {
            return;
        };
        // Each finished load repaints, and the visible rows ask again.
        if !self.settings.images
            || self.emojis.pending.len() >= MAX_LOADING
            || !self.emojis.wants(&key)
        {
            return;
        }
        let job = cx.background_spawn(crate::media::emoji::load(path.clone(), key.clone()));
        let source = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let picture = job.await.ok();
            let _ = this.update(cx, |s, cx| {
                s.emojis.pending.remove(&source);
                if picture.is_some() {
                    // An image can be taller than the name it replaces.
                    s.history.remeasure();
                }
                s.emojis.remember(source, picture, cx);
                cx.notify();
            });
        });
        self.emojis.pending.insert(key, task);
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, CAPACITY, EmojiImage, EmojiSource, Emojis, Inbox, RenderImage};
    use crate::actions::CustomEmoji;
    use gpui_kit::{AppContext, TestAppContext, base::Root, px, size, test::TestWindowExt};

    fn key(message: u32) -> EmojiImage {
        EmojiImage {
            chat: "ab01".into(),
            message,
        }
    }

    fn picture() -> Arc<RenderImage> {
        let frame = image::Frame::new(image::RgbaImage::new(96, 96));
        Arc::new(RenderImage::new(vec![frame]))
    }

    #[gpui_kit::test]
    fn loaded_emoji_replace_names_in_text_and_reactions(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let mut view = None;
        let handle = cx.open_window(size(px(940.), px(620.)), |window, cx| {
            let entity = cx.new(|cx| {
                let mut chats = crate::preview::conversations();
                chats.truncate(1);
                chats[0].messages.truncate(1);
                let msg = &mut chats[0].messages[0];
                msg.body = ":party:".into();
                msg.meta.emojis = vec![CustomEmoji {
                    alias: "party".into(),
                    source: EmojiSource::Image(key(7)),
                }];
                msg.meta.reactions = vec![(":party:".into(), vec!["eli".into()])];
                let mut s = Inbox::new(chats, window, cx);
                s.selected = Some("api".into());
                s.history.reset(1);
                s
            });
            view = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let view = view.unwrap();
        let height = |cx: &mut TestAppContext| {
            cx.update_window(handle.into(), |_, w, cx| {
                w.render_frame(cx);
                w.find(("part", 0usize)).bounds().size.height
            })
            .unwrap()
        };
        // The preview has no service. The name stays readable.
        let before = height(cx);
        cx.update_window(handle.into(), |_, w, _| {
            assert!(w.try_find("custom-emoji").is_none());
        })
        .unwrap();
        view.update(cx, |s, cx| {
            s.emojis.remember(key(7), Some(picture()), cx);
            s.history.remeasure();
            cx.notify();
        });
        height(cx);
        cx.run_until_parked();
        assert!(height(cx) > before);
        cx.update_window(handle.into(), |_, w, _| {
            assert!(w.find("custom-emoji").visible());
        })
        .unwrap();
        // The image preference covers emoji too.
        view.update(cx, |s, cx| {
            s.settings.images = false;
            s.history.remeasure();
            cx.notify();
        });
        height(cx);
        cx.run_until_parked();
        assert_eq!(height(cx), before);
        cx.update_window(handle.into(), |_, w, _| {
            assert!(w.try_find("custom-emoji").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn failures_wait_before_retrying_and_the_cache_stays_bounded(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut emojis = Emojis::default();
            assert!(emojis.wants(&key(1)));
            emojis.remember(key(1), None, cx);
            assert!(!emojis.wants(&key(1)));
            assert!(emojis.picture(&key(1)).is_none());
            for id in 2..=CAPACITY as u32 + 1 {
                emojis.remember(key(id), Some(picture()), cx);
            }
            assert_eq!(emojis.cache.len(), CAPACITY);
            assert!(emojis.wants(&key(1)));
            assert!(!emojis.wants(&key(CAPACITY as u32 + 1)));
        });
    }
}
