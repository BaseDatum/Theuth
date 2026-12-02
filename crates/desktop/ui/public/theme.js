// Same rule as src/lib/theme.ts, run blocking in <head> before first paint so dark mode never flashes bone.
// External (not inline) because both the Tauri and relay CSPs are `script-src 'self'`.
var t = localStorage.getItem('theme')
if (t === 'dark' || (t !== 'light' && matchMedia('(prefers-color-scheme: dark)').matches))
  document.documentElement.classList.add('dark')
if (localStorage.getItem('ui.liquidGlass') === 'true')
  document.documentElement.setAttribute('data-glass', 'on')

// Pop-out windows (`?window=popout-*`): unhide the pre-JS LaunchCard splash before first paint so
// newly opened windows never sit blank while the JS bundle downloads and evaluates.
try {
  var params = new URLSearchParams(location.search)
  var win = params.get('window')
  if (win && win.indexOf('popout-') === 0) {
    document.documentElement.dataset.popoutBoot = '1'
    var segs = location.pathname.split('/')
    var head = segs[1] || ''
    var sub = segs[2] || ''
    var tileNames = {
      diagram: 'diagram',
      whiteboard: 'whiteboard',
      media: 'media',
      artifact: 'artifact',
      codemap: 'CodeMap',
      browser: 'browser',
      note: 'note',
      file: 'file',
      diff: 'diff',
      vm: 'VM desktop',
      'tasks-graph': 'task graph',
      terminals: 'terminal',
      'job-terminal': 'terminal',
      'job-log': 'job log',
      jobs: 'jobs',
      memory: 'context',
      prompt: 'system prompt',
      skill: 'skill',
      plugin: 'plugin',
      'new-task': 'new task',
      view: 'view',
    }
    var subject =
      head === 'tile'
        ? tileNames[decodeURIComponent(sub)] || 'window'
        : head === 'artifacts'
          ? 'artifact'
          : head === 'c'
            ? 'chat'
            : head === 'notes'
              ? 'note'
              : head === 'notebooks'
                ? 'notebook'
                : head === 'meetings'
                  ? params.get('pane') === 'note'
                    ? 'meeting note'
                    : 'meeting'
                  : head === 'pty' || head === 'terminal'
                    ? 'terminal'
                    : head === 'codemap'
                      ? 'CodeMap'
                      : head === 'talk'
                        ? 'talk'
                        : head === 'vm'
                          ? 'VM desktop'
                          : head === 'web'
                            ? 'web view'
                            : head === 'file'
                              ? 'file'
                              : head === 'diff'
                                ? 'diff'
                                : head === 'decks'
                                  ? 'deck'
                                  : 'window'
    document.documentElement.dataset.popoutSubject = subject
    document.addEventListener(
      'DOMContentLoaded',
      function () {
        var titleEl = document.getElementById('popout-boot-title')
        var loadEl = document.querySelector('.popout-boot-load')
        if (titleEl) titleEl.textContent = 'Opening ' + subject
        if (loadEl) loadEl.textContent = 'Loading ' + subject + '…'
      },
      { once: true },
    )
  }
} catch (_) {}
