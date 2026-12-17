/**
 * Bun (<= 1.4.2) resolves `undici` to its built-in shim even with the real package installed, and that
 * shim has no `interceptors.decompress`, which jsdom >= 31.1 calls in every `new JSDOM()`
 * (https://github.com/oven-sh/bun/issues/50422, fixed upstream by oven-sh/bun#50428 after 1.4.2).
 * Install a pass-through interceptor when it is missing. jsdom only routes network loads (subresources,
 * XHR) through it; the DOMs here never make one. Import before `jsdom`; a no-op once Bun ships the fix.
 */
import { interceptors } from "undici";

const slots = interceptors as unknown as Record<string, unknown>;
slots.decompress ??= () => (dispatch: unknown) => dispatch;
