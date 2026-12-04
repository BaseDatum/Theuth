# Media kit contract (shared by the three build lanes)

Branch `feat/media-kit`, worktree `/Users/sky/Develop/skymoore/theuth-media`. This file is the only interface
between the lanes; a lane that must change it says so in its final message instead of editing it.

## Owner rules
- Fully agent-driveable: everything a user can do in a player or viewer, an agent can do by tool call;
  the user just directs or adjusts when they want to.
- Single binary: no FFmpeg/ffprobe, no Node/Python at runtime. Probe and waveform peaks in Rust (symphonia,
  already a workspace dependency); posters/thumbnails from a hidden <video> drawn to canvas in the webview.
- UI libraries (all permissive): Video.js 10 `@videojs/react` (Apache-2.0), `wavesurfer.js` + `@wavesurfer/react`
  (BSD-3), `react-compare-slider` (MIT), `yet-another-react-lightbox` (MIT), `@annotorious/react` (BSD-3, adopted
  2026-12-04 for feedback on generations), captions via `media-captions` from github.com/vidstack/captions (MIT).
  Verify each version and licence from the npm registry before adding.

## 1. Showing media (`show{path}`)
`show` of a video (.mp4 .webm .mov .m4v), audio (.mp3 .wav .ogg .m4a .flac .aac) or image file produces an
artifact card whose kind is `video`, `audio` or `image`. Card metadata (Rust → UI), JSON:
```
MediaMeta { kind: "video"|"audio"|"image", path, mime, bytes,
            duration_ms?, width?, height?, fps?, sample_rate?, channels?,
            peaks_url?   // pre-computed waveform peaks JSON {"peaks":[[min,max],...], "per_second": N}
            captions?: [{lang, label, path}]   // sibling .vtt/.srt files with the same stem
            poster?: path, group?: string }    // group: images shown together become one gallery card
```
Several images shown in one turn, or `show{paths:[...]}`, render as one gallery card (lightbox).
`show{path, compare_to}` renders an image before/after compare slider.

## 2. Agent control (runtime function `media_control`)
`media_control(card, action, ...)` where card is the artifact id/call id of the shown card. Actions:
`play`, `pause`, `seek{ms}`, `frame_step{n}`, `rate{x}`, `loop{a_ms,b_ms}|loop{off}`, `mute{bool}`, `volume{0..1}`,
`captions{lang|off}`, `zoom{factor}` (audio waveform), `region{a_ms,b_ms,label}` (audio/video marker),
`open{index}` (gallery), `compare{position 0..1}`, `snapshot{}` → returns a PNG path of the current frame,
`state{}` → returns {time_ms, playing, rate, loop, regions, annotations}.
Transport: Rust registers the tool and emits a UI event `media:control` {card, action, args, request_id};
the UI card replies `media:reply` {request_id, ok, result|error}. Reuse the existing Rust↔UI event channel
other live cards use (find it; do not invent a second one). Timeout 10 s → error "no client showing that card".

## 3. User feedback to agents (Annotorious + timeline notes)
On images (and on a paused video frame) the user draws rectangles/polygons/freehand with Annotorious and types a
comment. Notes are W3C Web Annotation JSON, stored per card:
```
MediaNote { id, card, t_ms?, target: {selector: W3C FragmentSelector or SvgSelector, normalized 0..1},
            body: {text, tags?: string[]}, author: "user"|"agent", created }
```
Stored by Rust under the artifact (sidecar `<artifact>.notes.json`), read by `media_notes(card)` (runtime function)
and included in `media_control state{}`. A "Send feedback to agent" button posts a chat message
`[media feedback <card> · N notes]` with the notes inline so the agent can act on them. Agents can also add notes
(`media_notes_add(card, notes)`), shown as agent-authored pins.
