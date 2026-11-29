//! Fork (Neulus/limusic): YouTube's plain `WEB` client as a fallback for regions where YouTube
//! Music is Premium-only (South Korea, signed out or without Premium).
//!
//! There, WEB_REMIX `next` on a radio playlist answers with the seed row alone, `search` with
//! `FILTER_SONG` finds nothing and every home/explore browse is a "only available to Premium
//! members" message. The same InnerTube endpoints asked as the `WEB` client (same base URL) still
//! answer: `next` on `RDAMVM<id>` returns a 25-row mix, `search` returns video rows, and the
//! YouTube Music channel's home lists the region's chart playlists. Rows here are raw YouTube
//! videos (the uploader's title, a label as the channel), so callers clean them up through a bare
//! WEB_REMIX `next` per id, which still answers with the track's own title and artist.
//!
//! Everything goes out anonymously: none of this is attributable to the user's account.

use serde::Serialize;
use serde_json::Value;

use crate::clients::YouTubeClient;
use crate::models::metadata::{find_all, runs_text_opt};
use crate::transport::{Error, InnerTube};

/// YouTube's own "Videos" search filter (WEB client).
pub const WEB_FILTER_VIDEOS: &str = "EgIQAQ%3D%3D";

/// The "Music" channel on YouTube, whose home tab carries the region's chart playlists.
pub const MUSIC_CHANNEL_ID: &str = "UC-9-kyTW8ZkZNDHQJ6FgpwQ";

/// One video row from a `WEB` response.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebVideo {
    pub video_id: String,
    /// The upload's own title ("aespa 에스파 'Supernova' MV").
    pub title: String,
    /// The channel line. Often a label ("SMTOWN"), sometimes "SMTOWN and aespa".
    pub channel: String,
    pub channel_id: Option<String>,
    /// "3:14". Absent on live streams.
    pub duration: Option<String>,
    pub thumbnail: Option<String>,
    /// The channel wears YouTube's official-artist badge (the music note).
    pub artist_channel: bool,
    /// An auto-generated "<Artist> - Topic" channel: the row is a release's audio track.
    pub topic: bool,
}

impl WebVideo {
    /// Duration in seconds, when the row carries one.
    pub fn duration_secs(&self) -> Option<u64> {
        let d = self.duration.as_deref()?;
        d.split(':').try_fold(0u64, |acc, p| p.trim().parse::<u64>().ok().map(|n| acc * 60 + n))
    }
}

/// One card on the Music channel's home tab.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebLockup {
    /// A videoId for `video`, a playlist id for `playlist` / `station`.
    pub id: String,
    /// `video` | `playlist` | `station`.
    pub kind: &'static str,
    pub title: String,
    pub subtitle: Option<String>,
    pub thumbnail: Option<String>,
}

/// A titled row of cards on the Music channel's home tab.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebShelf {
    pub title: String,
    pub items: Vec<WebLockup>,
}

/// A playlist or curated mix read off YouTube's plain `WEB` client (`browse` or `next`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebPlaylist {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub thumbnail: Option<String>,
    pub items: Vec<WebVideo>,
}

impl InnerTube {
    /// The radio YouTube (not YouTube Music) builds on `video_id`: `next` as the WEB client with
    /// `playlist_id` (default `RDAMVM<video_id>`). The seed is normally the first row.
    pub async fn web_mix(
        &self,
        web: &YouTubeClient,
        video_id: &str,
        playlist_id: Option<&str>,
    ) -> Result<Vec<WebVideo>, Error> {
        let playlist = playlist_id.map_or_else(|| format!("RDAMVM{video_id}"), str::to_owned);
        self.web_next(web, Some(video_id), &playlist).await
    }

    /// A radio playlist with no seed track (an artist's `RDEM…`/`RDAO…`), as the WEB client.
    pub async fn web_radio(
        &self,
        web: &YouTubeClient,
        playlist_id: &str,
    ) -> Result<Vec<WebVideo>, Error> {
        self.web_next(web, None, playlist_id).await
    }

    /// A curated or mix playlist (`RDCLAK…`, `VLRDCLAK…`, `RDEM…`, …) via the WEB client: tries
    /// `browse` on `VL<id>` for full header + track list, and falls back to `next` on `<id>` when
    /// YouTube serves the station only through its watch-next playlist panel.
    pub async fn web_playlist(
        &self,
        web: &YouTubeClient,
        playlist_id: &str,
    ) -> Result<WebPlaylist, Error> {
        let raw_id = playlist_id.strip_prefix("VL").unwrap_or(playlist_id);
        let browse_id = format!("VL{raw_id}");

        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct BrowseBody {
            context: crate::models::context::Context,
            browse_id: String,
        }
        let browse_body = BrowseBody { context: self.context_anonymous(web), browse_id };
        let browse_res = self.post_no_heal("browse", web, &browse_body, false).await;
        let mut page = match &browse_res {
            Ok(v) => parse_web_playlist(v),
            Err(_) => WebPlaylist::default(),
        };

        if page.items.is_empty() {
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct NextBody {
                context: crate::models::context::Context,
                playlist_id: String,
            }
            let next_body =
                NextBody { context: self.context_anonymous(web), playlist_id: raw_id.to_owned() };
            match self.post_no_heal("next", web, &next_body, false).await {
                Ok(v) => {
                    let mix = parse_web_mix_page(&v);
                    if page.title.is_none() {
                        page.title = mix.title;
                    }
                    if page.subtitle.is_none() {
                        page.subtitle = mix.subtitle;
                    }
                    if page.description.is_none() {
                        page.description = mix.description;
                    }
                    if page.thumbnail.is_none() {
                        page.thumbnail = mix.thumbnail;
                    }
                    page.items = mix.items;
                }
                Err(e) => {
                    if let Err(browse_err) = browse_res {
                        return Err(browse_err);
                    }
                    if page.title.is_none() {
                        return Err(e);
                    }
                }
            }
        }

        if page.thumbnail.is_none() {
            page.thumbnail = page.items.first().and_then(|v| v.thumbnail.clone());
        }
        Ok(page)
    }

    async fn web_next(
        &self,
        web: &YouTubeClient,
        video_id: Option<&str>,
        playlist_id: &str,
    ) -> Result<Vec<WebVideo>, Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body {
            context: crate::models::context::Context,
            #[serde(skip_serializing_if = "Option::is_none")]
            video_id: Option<String>,
            playlist_id: String,
        }
        let body = Body {
            context: self.context_anonymous(web),
            video_id: video_id.map(str::to_owned),
            playlist_id: playlist_id.to_owned(),
        };
        let value = self.post_no_heal("next", web, &body, false).await?;
        Ok(parse_web_mix(&value))
    }

    /// YouTube's video search (WEB client, "Videos" filter), anonymous.
    pub async fn web_search_videos(
        &self,
        web: &YouTubeClient,
        query: &str,
    ) -> Result<Vec<WebVideo>, Error> {
        #[derive(Serialize)]
        struct Body {
            context: crate::models::context::Context,
            query: String,
            params: &'static str,
        }
        let body = Body {
            context: self.context_anonymous(web),
            query: query.to_owned(),
            params: WEB_FILTER_VIDEOS,
        };
        let value = self.post_no_heal("search", web, &body, false).await?;
        Ok(parse_web_search(&value))
    }

    /// Whether YouTube Music refuses this network: an anonymous home browse (`client` is the
    /// WEB_REMIX metadata client) that answers with the `MUSIC_UNAVAILABLE` "Premium only"
    /// message. One small request (~3 KB when restricted).
    pub async fn ytm_restricted(&self, client: &YouTubeClient) -> Result<bool, Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body {
            context: crate::models::context::Context,
            browse_id: &'static str,
        }
        let body = Body { context: self.context_anonymous(client), browse_id: "FEmusic_home" };
        let value = self.post_no_heal("browse", client, &body, false).await?;
        Ok(is_premium_only(&value))
    }

    /// The shelves on the YouTube "Music" channel's home tab for country `gl` (`KR`): chart
    /// playlists ("Top 100 Songs South Korea"), curated stations and a few rows of videos.
    pub async fn web_music_channel(
        &self,
        web: &YouTubeClient,
        gl: &str,
    ) -> Result<Vec<WebShelf>, Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body {
            context: crate::models::context::Context,
            browse_id: &'static str,
        }
        let mut context = self.context_anonymous(web);
        if gl.len() == 2 && gl.chars().all(|c| c.is_ascii_uppercase()) {
            context.client.gl = gl.to_owned();
        }
        let body = Body { context, browse_id: MUSIC_CHANNEL_ID };
        let value = self.post_no_heal("browse", web, &body, false).await?;
        Ok(parse_music_channel(&value))
    }
}

/// The rows of a WEB `next` playlist panel.
pub fn parse_web_mix(root: &Value) -> Vec<WebVideo> {
    let mut out: Vec<WebVideo> = Vec::new();
    for p in find_all(root, "playlistPanelVideoRenderer") {
        let Some(video_id) = p.get("videoId").and_then(Value::as_str) else { continue };
        if out.iter().any(|v| v.video_id == video_id) {
            continue;
        }
        let Some(title) = p.get("title").and_then(text) else { continue };
        let byline = p.get("shortBylineText").or_else(|| p.get("longBylineText"));
        let channel = byline.and_then(text).unwrap_or_default();
        out.push(WebVideo {
            video_id: video_id.to_owned(),
            title,
            topic: is_topic(&channel),
            channel,
            channel_id: byline.and_then(first_browse_id),
            duration: p.get("lengthText").and_then(text),
            thumbnail: thumbnail(p.get("thumbnail")),
            artist_channel: false,
        });
    }
    out
}

/// Header + rows of a WEB `next` playlist panel (e.g. curated `RDCLAK…` stations and mixes).
pub fn parse_web_mix_page(root: &Value) -> WebPlaylist {
    let panel = root
        .pointer("/contents/twoColumnWatchNextResults/playlist/playlist")
        .or_else(|| find_all(root, "playlistPanelRenderer").into_iter().next());
    let title = panel.and_then(|p| {
        p.get("title")
            .and_then(|t| t.as_str().map(str::to_owned).or_else(|| text(t)))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    });
    let subtitle = panel.and_then(|p| {
        p.get("ownerName")
            .or_else(|| p.get("shortBylineText"))
            .or_else(|| p.get("longBylineText"))
            .and_then(|v| v.as_str().map(str::to_owned).or_else(|| text(v)))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    });
    let items = parse_web_mix(root);
    let thumbnail = items.first().and_then(|v| v.thumbnail.clone());
    WebPlaylist { title, subtitle, description: None, thumbnail, items }
}

/// Header + rows of a WEB `browse` playlist page (`VL…`). Supports both the classic
/// `playlistHeaderRenderer` + `playlistVideoRenderer` layout and the newer `pageHeaderViewModel`.
pub fn parse_web_playlist(root: &Value) -> WebPlaylist {
    let header = find_all(root, "playlistHeaderRenderer").into_iter().next();
    let page_header = find_all(root, "pageHeaderViewModel").into_iter().next();
    let meta = find_all(root, "playlistMetadataRenderer").into_iter().next();
    let micro = find_all(root, "microformatDataRenderer").into_iter().next();

    let str_or_text = |v: &Value| -> Option<String> {
        v.as_str()
            .map(str::to_owned)
            .or_else(|| text(v))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };

    let title = header
        .and_then(|h| h.get("title").and_then(str_or_text))
        .or_else(|| {
            page_header.and_then(|h| {
                h.pointer("/title/dynamicTextViewModel/text/content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
        })
        .or_else(|| meta.and_then(|m| m.get("title").and_then(str_or_text)))
        .or_else(|| micro.and_then(|m| m.get("title").and_then(str_or_text)));

    let subtitle = header
        .and_then(|h| {
            h.get("ownerText")
                .or_else(|| h.get("bylineText"))
                .or_else(|| h.get("numVideosText"))
                .and_then(str_or_text)
        })
        .or_else(|| {
            page_header.and_then(|h| {
                find_all(h, "metadataParts")
                    .into_iter()
                    .filter_map(Value::as_array)
                    .flatten()
                    .find_map(|p| p.pointer("/text/content").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
        });

    let description = header
        .and_then(|h| h.get("descriptionText").and_then(str_or_text))
        .or_else(|| meta.and_then(|m| m.get("description").and_then(str_or_text)))
        .or_else(|| micro.and_then(|m| m.get("description").and_then(str_or_text)));

    let header_thumb = header
        .and_then(|h| {
            h.pointer("/playlistHeaderBanner/heroPlaylistThumbnailRenderer/thumbnail")
                .and_then(|t| thumbnail(Some(t)))
        })
        .or_else(|| {
            page_header.and_then(|h| {
                find_all(h.get("heroImage").unwrap_or(&Value::Null), "sources")
                    .into_iter()
                    .filter_map(Value::as_array)
                    .find_map(|s| s.last()?.get("url")?.as_str().map(str::to_owned))
            })
        })
        .or_else(|| micro.and_then(|m| thumbnail(m.get("thumbnail"))));

    let mut items: Vec<WebVideo> = Vec::new();
    for v in find_all(root, "playlistVideoRenderer") {
        let Some(video_id) = v.get("videoId").and_then(Value::as_str) else { continue };
        if items.iter().any(|o| o.video_id == video_id) {
            continue;
        }
        let Some(title) = v.get("title").and_then(text) else { continue };
        let byline = v.get("shortBylineText").or_else(|| v.get("longBylineText"));
        let channel = byline.and_then(text).unwrap_or_default();
        items.push(WebVideo {
            video_id: video_id.to_owned(),
            title,
            topic: is_topic(&channel),
            channel,
            channel_id: byline.and_then(first_browse_id),
            duration: v.get("lengthText").and_then(text),
            thumbnail: thumbnail(v.get("thumbnail")),
            artist_channel: false,
        });
    }
    if items.is_empty() {
        items = parse_web_mix(root);
    }
    let thumbnail = header_thumb.or_else(|| items.first().and_then(|v| v.thumbnail.clone()));

    WebPlaylist { title, subtitle, description, thumbnail, items }
}

/// The video rows of a WEB `search` response, in YouTube's order. Shelves, ads and channel rows
/// are skipped; so are rows nested inside a shelf ("People also watched"), which are not results.
pub fn parse_web_search(root: &Value) -> Vec<WebVideo> {
    let mut out: Vec<WebVideo> = Vec::new();
    for section in find_all(root, "itemSectionRenderer") {
        let Some(rows) = section.get("contents").and_then(Value::as_array) else { continue };
        for row in rows {
            let Some(v) = row.get("videoRenderer") else { continue };
            let Some(video_id) = v.get("videoId").and_then(Value::as_str) else { continue };
            if out.iter().any(|o| o.video_id == video_id) {
                continue;
            }
            let Some(title) = v.get("title").and_then(text) else { continue };
            let owner = v.get("ownerText").or_else(|| v.get("longBylineText"));
            let channel = owner.and_then(text).unwrap_or_default();
            let artist_channel = find_all(v.get("ownerBadges").unwrap_or(&Value::Null), "style")
                .into_iter()
                .any(|s| s.as_str() == Some("BADGE_STYLE_TYPE_VERIFIED_ARTIST"));
            out.push(WebVideo {
                video_id: video_id.to_owned(),
                title,
                topic: is_topic(&channel),
                channel,
                channel_id: owner.and_then(first_browse_id),
                duration: v.get("lengthText").and_then(text),
                thumbnail: thumbnail(v.get("thumbnail")),
                artist_channel,
            });
        }
    }
    out
}

/// A YouTube Music browse that came back as the region's "Premium members only" message.
pub fn is_premium_only(root: &Value) -> bool {
    find_all(root, "messageRenderer").into_iter().any(|m| {
        m.get("icon").and_then(|i| i.get("iconType")).and_then(Value::as_str)
            == Some("MUSIC_UNAVAILABLE")
    })
}

/// The Music channel's home shelves (`richShelfRenderer` rows of `lockupViewModel` cards).
pub fn parse_music_channel(root: &Value) -> Vec<WebShelf> {
    let mut out = Vec::new();
    for shelf in find_all(root, "richShelfRenderer") {
        let Some(title) = shelf.get("title").and_then(text) else { continue };
        let items: Vec<WebLockup> = shelf
            .get("contents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|c| c.pointer("/richItemRenderer/content/lockupViewModel"))
            .filter_map(parse_lockup)
            .collect();
        if !items.is_empty() {
            out.push(WebShelf { title, items });
        }
    }
    out
}

fn parse_lockup(lv: &Value) -> Option<WebLockup> {
    let id = lv.get("contentId")?.as_str()?.to_owned();
    let kind = match lv.get("contentType")?.as_str()? {
        "LOCKUP_CONTENT_TYPE_VIDEO" => "video",
        "LOCKUP_CONTENT_TYPE_PLAYLIST" => "playlist",
        "LOCKUP_CONTENT_TYPE_STATION" => "station",
        _ => return None,
    };
    let md = lv.pointer("/metadata/lockupMetadataViewModel")?;
    let title = md.pointer("/title/content")?.as_str()?.to_owned();
    let subtitle = find_all(md.get("metadata").unwrap_or(&Value::Null), "metadataParts")
        .into_iter()
        .filter_map(Value::as_array)
        .flatten()
        .find_map(|p| p.pointer("/text/content").and_then(Value::as_str))
        .map(str::to_owned);
    let thumbnail = find_all(lv.get("contentImage").unwrap_or(&Value::Null), "sources")
        .into_iter()
        .filter_map(Value::as_array)
        .find_map(|s| s.last()?.get("url")?.as_str().map(str::to_owned));
    Some(WebLockup { id, kind, title, subtitle, thumbnail })
}

/// The country YouTube placed this session in, read off a `visitorData` token (`KR`). The token
/// is base64url protobuf whose field 6 holds `{1: "<country>"}`; YouTube assigns it from the
/// requesting IP, which is what decides both the region lock and the charts that make sense.
pub fn visitor_country(visitor_data: &str) -> Option<String> {
    use base64::Engine;
    let raw = urlencoding::decode(visitor_data).ok()?;
    let trimmed = raw.trim_end_matches('=');
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed))
        .ok()?;
    let geo = proto_field(&bytes, 6)?;
    let cc = proto_field(geo, 1)?;
    (cc.len() == 2 && cc.iter().all(u8::is_ascii_uppercase))
        .then(|| String::from_utf8_lossy(cc).into_owned())
}

/// The first length-delimited field `want` in a protobuf message, skipping everything else.
fn proto_field(mut buf: &[u8], want: u64) -> Option<&[u8]> {
    fn varint(buf: &mut &[u8]) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (&b, rest) = buf.split_first()?;
            *buf = rest;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    while !buf.is_empty() {
        let key = varint(&mut buf)?;
        match key & 7 {
            0 => {
                varint(&mut buf)?;
            }
            1 => buf = buf.get(8..)?,
            2 => {
                let len = usize::try_from(varint(&mut buf)?).ok()?;
                let (field, rest) = (buf.get(..len)?, buf.get(len..)?);
                if key >> 3 == want {
                    return Some(field);
                }
                buf = rest;
            }
            5 => buf = buf.get(4..)?,
            _ => return None,
        }
    }
    None
}

/// `simpleText` or joined `runs`.
fn text(v: &Value) -> Option<String> {
    v.get("simpleText")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| runs_text_opt(v))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn first_browse_id(v: &Value) -> Option<String> {
    v.get("runs")?
        .as_array()?
        .iter()
        .find_map(|r| r.pointer("/navigationEndpoint/browseEndpoint/browseId")?.as_str())
        .map(str::to_owned)
}

fn thumbnail(v: Option<&Value>) -> Option<String> {
    v?.get("thumbnails")?.as_array()?.last()?.get("url")?.as_str().map(str::to_owned)
}

fn is_topic(channel: &str) -> bool {
    channel.ends_with(" - Topic")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn web_mix_rows() {
        let rows = parse_web_mix(&fixture("web_next_mix.json"));
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].video_id, "phuiiNCxRMg");
        assert_eq!(rows[0].title, "aespa 에스파 'Supernova' MV");
        assert_eq!(rows[0].channel, "SMTOWN");
        assert_eq!(rows[0].channel_id.as_deref(), Some("UCEf_Bc-KVd7onSeifS3py9g"));
        assert_eq!(rows[0].duration.as_deref(), Some("3:14"));
        assert_eq!(rows[0].duration_secs(), Some(194));
        assert!(rows[0].thumbnail.as_deref().is_some_and(|t| t.contains("phuiiNCxRMg")));
        assert_eq!(rows[2].title, "LOVE DIVE");
        assert_eq!(rows[2].channel, "IVE");
        assert_eq!(rows[3].channel, "SMTOWN and aespa");
        assert!(rows.iter().all(|r| !r.topic && !r.artist_channel));
    }

    #[test]
    fn web_search_rows_skip_shelves() {
        let rows = parse_web_search(&fixture("web_search_videos.json"));
        let ids: Vec<&str> = rows.iter().map(|r| r.video_id.as_str()).collect();
        assert_eq!(ids, ["djV11Xbc914", "kmDBDn8Ju6w", "-iKeUC5_Wyw", "MIgK3zOk0zg"]);
        assert_eq!(rows[0].title, "a-ha - Take On Me (Official Video) [4K]");
        assert_eq!(rows[0].channel, "a-ha");
        assert!(rows[0].artist_channel);
        assert!(!rows[1].artist_channel);
        assert_eq!(rows[1].channel, "7clouds Acoustic");
        assert_eq!(rows[3].duration.as_deref(), Some("3:49"));
        assert!(rows[0].channel_id.as_deref().is_some_and(|c| c.starts_with("UC")));
    }

    #[test]
    fn premium_only_home() {
        assert!(is_premium_only(&fixture("ytm_home_premium_only.json")));
        assert!(!is_premium_only(&fixture("web_next_mix.json")));
    }

    #[test]
    fn music_channel_shelves() {
        let shelves = parse_music_channel(&fixture("web_music_channel.json"));
        let titles: Vec<&str> = shelves.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Today's Biggest Hits", "Top Charts", "이번주 베스트"]);
        let charts = &shelves[1].items;
        assert_eq!(charts[0].kind, "playlist");
        assert_eq!(charts[0].id, "PL4fGSI1pDJn6jXS_Tv_N9B8Z0HTRVJE0m");
        assert_eq!(charts[0].title, "Top 100 Songs South Korea");
        assert_eq!(shelves[0].items[0].kind, "station");
        let video = &shelves[2].items[0];
        assert_eq!(video.kind, "video");
        assert_eq!(video.id, "c8LmsX4xMvs");
        assert!(video.subtitle.as_deref().is_some_and(|s| s.starts_with("1theK")));
        assert!(video.thumbnail.is_some());
    }

    #[test]
    fn country_from_visitor_data() {
        assert_eq!(
            visitor_country("Cgt1Y3pIMUtieXBONCi8zqbYBjIKCgJLUhIEGgAgIw%3D%3D").as_deref(),
            Some("KR")
        );
        assert_eq!(
            visitor_country("CgtWOVp5YXBfTHZaZyjizqbYBjIKCgJLUhIEGgAgag==").as_deref(),
            Some("KR")
        );
        assert_eq!(visitor_country("not base64!"), None);
        assert_eq!(visitor_country(""), None);
    }

    #[test]
    fn web_mix_page_reads_panel_title_and_rows() {
        let page = parse_web_mix_page(&fixture("web_next_mix.json"));
        assert_eq!(page.title.as_deref(), Some("Mix - aespa 에스파 'Supernova' MV"));
        assert_eq!(page.items.len(), 4);
        assert!(page.thumbnail.as_deref().is_some_and(|t| t.contains("phuiiNCxRMg")));
    }

    #[test]
    fn web_playlist_reads_header_and_video_rows() {
        let root = serde_json::json!({
            "header": {
                "playlistHeaderRenderer": {
                    "title": { "simpleText": "K-HITLIST" },
                    "ownerText": { "runs": [{ "text": "YouTube Music" }] },
                    "descriptionText": { "simpleText": "Today's biggest K-Pop hits." },
                    "playlistHeaderBanner": {
                        "heroPlaylistThumbnailRenderer": {
                            "thumbnail": { "thumbnails": [{ "url": "https://img/khit.jpg" }] }
                        }
                    }
                }
            },
            "contents": {
                "items": [
                    {
                        "playlistVideoRenderer": {
                            "videoId": "vid1",
                            "title": { "runs": [{ "text": "Supernova" }] },
                            "shortBylineText": { "runs": [{ "text": "aespa - Topic" }] },
                            "lengthText": { "simpleText": "2:59" },
                            "thumbnail": { "thumbnails": [{ "url": "https://img/1.jpg" }] }
                        }
                    },
                    {
                        "playlistVideoRenderer": {
                            "videoId": "vid1",
                            "title": { "runs": [{ "text": "Duplicate" }] }
                        }
                    },
                    {
                        "playlistVideoRenderer": {
                            "videoId": "vid2",
                            "title": { "simpleText": "Whiplash" },
                            "shortBylineText": { "runs": [{ "text": "aespa" }] },
                            "lengthText": { "simpleText": "3:04" }
                        }
                    }
                ]
            }
        });
        let pl = parse_web_playlist(&root);
        assert_eq!(pl.title.as_deref(), Some("K-HITLIST"));
        assert_eq!(pl.subtitle.as_deref(), Some("YouTube Music"));
        assert_eq!(pl.description.as_deref(), Some("Today's biggest K-Pop hits."));
        assert_eq!(pl.thumbnail.as_deref(), Some("https://img/khit.jpg"));
        assert_eq!(pl.items.len(), 2);
        assert_eq!(pl.items[0].video_id, "vid1");
        assert!(pl.items[0].topic);
        assert_eq!(pl.items[1].video_id, "vid2");
        assert!(!pl.items[1].topic);
    }

    #[cfg(feature = "integration-tests")]
    #[tokio::test]
    async fn live_web_fallback() {
        let clients = crate::Clients::bundled();
        let web = clients.get("WEB").unwrap();
        let remix = clients.get(crate::METADATA_CLIENT).unwrap();
        let it = InnerTube::new(crate::Session::default(), None).unwrap();
        let mix = it.web_mix(web, "phuiiNCxRMg", None).await.unwrap();
        eprintln!("web_mix: {} rows, first {:?}", mix.len(), mix.first().map(|v| &v.title));
        assert!(mix.len() >= 15);
        let found = it.web_search_videos(web, "a-ha take on me").await.unwrap();
        eprintln!("web_search: {:?}", found.iter().take(3).map(|v| &v.title).collect::<Vec<_>>());
        assert!(found.len() >= 5);
        let restricted = it.ytm_restricted(remix).await.unwrap();
        eprintln!("ytm restricted here: {restricted}");
        let shelves = it.web_music_channel(web, "KR").await.unwrap();
        eprintln!("music channel: {:?}", shelves.iter().map(|s| &s.title).collect::<Vec<_>>());
        assert!(shelves.iter().any(|s| s.items.iter().any(|i| i.kind == "playlist")));
    }
}
