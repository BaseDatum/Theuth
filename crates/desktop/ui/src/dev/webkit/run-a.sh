#!/bin/bash
# Scenario A on WebKit: a single click on an INACTIVE terminal tab's × (two tabs in one panel, t1 inactive, t2 selected).
# usage: run-a.sh <base-url> <runs> [outdir]      (needs ./wk: swiftc -O wk.swift -o /tmp/c7fae-wk/wk)
BASE=${1:-http://127.0.0.1:5791}; N=${2:-10}; OUT=${3:-/tmp/c7fae-wk/out}; WK=${WK:-/tmp/c7fae-wk/wk}
mkdir -p "$OUT"
TAB="(()=>{const t=[...document.querySelectorAll('[data-trellis-part=tab]')].find(e=>e.dataset.view.includes('t1'));const r=t.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]})()"
X="(()=>{const t=[...document.querySelectorAll('[data-trellis-part=tab]')].find(e=>e.dataset.view.includes('t1'));const r=t.querySelector('[data-trellis-part=tab-close]').getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]})()"
RESULT="(()=>{const t1=[...document.querySelectorAll('[data-trellis-part=tab]')].some(e=>e.dataset.view.includes('t1'));const ev=window.__events;return JSON.stringify({closed:!t1,hasFocus:document.hasFocus(),shell:window.__shell,events:t1?ev:ev.length})})()"
for focus in ${FOCUS:-focused blurred}; do
  for pre in ${PRES:-fresh tabhover xhover}; do
    f="$OUT/a-$focus-$pre.txt"; : > "$f"
    q=''; [ $focus = blurred ] && q='?blur'
    for i in $(seq 1 "$N"); do
      { echo "clear"; echo "open $BASE/src/dev/tab-close-fixture.html$q"
        echo "front"; echo "wait window.__ready===true 40000"
        echo "sleep 300"
        case $pre in
          tabhover) echo "move $TAB"; echo "sleep 1500";;
          xhover) echo "move $X"; echo "sleep 1500";;
        esac
        echo "click $X 50"
        echo "sleep 500"
        echo "eval $RESULT"
      } >> "$f.script"
    done
    "$WK" "$f.script" > "$f" 2>&1
    rm -f "$f.script"
    echo "$focus/$pre: $(grep -c '"closed":true' "$f") of $N closed on the first click"
  done
done
