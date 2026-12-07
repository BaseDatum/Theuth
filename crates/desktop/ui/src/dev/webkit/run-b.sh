#!/bin/bash
# Scenario B on WebKit: ⋯ (Session menu) then Open in CLI once, in the subagent's chat (`qachild`, parent `qa` in the sidebar), with the
# parent chat beside it (`?both`), and in the parent chat for comparison (`?parent`); menu opened by click or by keyboard (Enter).
# usage: run-b.sh <base-url> <runs> [outdir]      (needs ./wk: swiftc -O wk.swift -o /tmp/c7fae-wk/wk)
BASE=${1:-http://127.0.0.1:5791}; N=${2:-10}; OUT=${3:-/tmp/c7fae-wk/out}; WK=${WK:-/tmp/c7fae-wk/wk}
mkdir -p "$OUT"
# the ⋯ of the pane showing `qachild` (`qa` for ?parent): with ?both the parent's pane sits beside it, and left of it
trigger() { # sets TRIG, TRIGPT for the chat's view
TRIG="[...document.querySelectorAll('[aria-label=\"Session menu\"]')].find(e=>e.closest('[data-view]')?.dataset.view==='$VIEW')"
TRIGPT="(()=>{const r=$TRIG.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]})()"
}
ITEM="[...document.querySelectorAll('[role=menuitem]')].find(e=>e.textContent.trim()==='Open in CLI')"
ITEMPT="(()=>{const r=$ITEM.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]})()"
RESULT="(()=>{const tiles=[...document.querySelectorAll('[data-trellis-part=tab]')].filter(e=>decodeURIComponent(e.dataset.view).includes('/terminal/')).length+document.querySelectorAll('.xterm').length;const toast=[...document.querySelectorAll('[data-sonner-toast]')].map(e=>e.textContent.slice(0,80));return JSON.stringify({opened:window.__shell.some(l=>l.startsWith('shell_input')),hasFocus:document.hasFocus(),menuStillOpen:!!document.querySelector('[role=menu]'),xterms:document.querySelectorAll('.xterm').length,toast,shell:window.__shell,events:window.__events.length})})()"
for chat in ${CHATS:-parent child both}; do
  VIEW=qachild; [ $chat = parent ] && VIEW=qa
  trigger
  for open in ${OPENS:-click key}; do
    for pre in ${PRES:-fresh hover}; do
      [ $chat = parent ] && [ $open = key ] && continue
      q=''; [ $chat = parent ] && q='?parent'; [ $chat = both ] && q='?both'
      f="$OUT/b-$chat-$open-$pre.txt"; : > "$f"
      for i in $(seq 1 "$N"); do
        { echo "clear"; echo "open $BASE/src/dev/session-menu-child-fixture.html$q"
          echo "front"
          echo "wait window.__ready===true 40000"
          echo "sleep 300"
          if [ $open = click ]; then echo "click $TRIGPT 50"
          else echo "eval ($TRIG).focus()"; echo "key return"; fi
          echo "wait !!document.querySelector('[role=menu]') 5000"
          echo "sleep 400"
          [ $pre = hover ] && { echo "move $ITEMPT"; echo "sleep 1000"; }
          echo "click $ITEMPT 50"
          echo "sleep 2500"
          echo "eval $RESULT"
          echo "print --"
        } >> "$f.script"
      done
      "$WK" "$f.script" > "$f" 2>&1
      rm -f "$f.script"
      echo "$chat/$open/$pre: $(grep -c '"opened":true' "$f") of $N opened a shell and typed into it, $(grep -c "resume $VIEW" "$f") typed --resume $VIEW; REKEY lines: $(grep -c REKEY "$f")"
    done
  done
done
