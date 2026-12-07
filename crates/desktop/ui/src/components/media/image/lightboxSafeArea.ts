import type { LightboxProps } from 'yet-another-react-lightbox'
import { safeInset } from '@/components/ui/safe-chrome'

/** `yet-another-react-lightbox` defaults the helper builds on (`dist/styles.css`, `plugins/thumbnails/thumbnails.css`). */
const TOOLBAR_PADDING = 8
const THUMBNAILS_PADDING = 16
/** WCAG 2.5.5 / Apple HIG minimum touch target. YARL's own buttons are 8 + 32 + 8 = 48; the floor keeps a theme change from shrinking them. */
const MIN_TARGET = 44

export type LightboxSafeAreaStyles = Pick<NonNullable<LightboxProps['styles']>, 'root' | 'button' | 'navigationPrev' | 'navigationNext'>

/**
 * The lightbox portal is a `position: fixed` full-viewport box, so on iPhone and iPad it reaches under the status bar,
 * the notch or Dynamic Island, the landscape side insets and the home indicator; YARL pads its toolbar by a flat 8px
 * and its thumbnail strip by 16px, which left the zoom and close buttons under the clock and the battery.
 * Add the app's `--safe-*` insets (`styles.css`: `env(safe-area-inset-*)`) on top of those paddings.
 * `env()` is 0 on desktop and web shells, so there every value computes to YARL's default.
 */
export function lightboxSafeAreaStyles(): LightboxSafeAreaStyles {
  return {
    root: {
      '--yarl__toolbar_padding': [
        safeInset('top', TOOLBAR_PADDING),
        safeInset('right', TOOLBAR_PADDING),
        `${TOOLBAR_PADDING}px`,
        safeInset('left', TOOLBAR_PADDING),
      ].join(' '),
      '--yarl__thumbnails_container_padding': [
        `${THUMBNAILS_PADDING}px`,
        safeInset('right', THUMBNAILS_PADDING),
        safeInset('bottom', THUMBNAILS_PADDING),
        safeInset('left', THUMBNAILS_PADDING),
      ].join(' '),
    },
    button: { minWidth: MIN_TARGET, minHeight: MIN_TARGET },
    navigationPrev: { left: 'var(--safe-left, 0px)' },
    navigationNext: { right: 'var(--safe-right, 0px)' },
  }
}
