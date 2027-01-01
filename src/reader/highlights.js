window.hoshiHighlights = {
    highlights: new Map(),
    searchHighlight: null,
    
    createHighlight(color, id) {
        const selection = window.getSelection();
        const range = selection.getRangeAt(0);
        
        const startPrefix = range.startContainer.textContent.substring(0, range.startOffset);
        const endPrefix = range.endContainer.textContent.substring(0, range.endOffset);
        
        const start = window.hoshiReader.nodeStartOffsets.get(range.startContainer) + window.hoshiReader.countChars(startPrefix);
        const rawStart = window.hoshiReader.nodeStartRawOffsets.get(range.startContainer) + window.hoshiReader.countRawChars(startPrefix);
        const rawEnd = window.hoshiReader.nodeStartRawOffsets.get(range.endContainer) + window.hoshiReader.countRawChars(endPrefix);
        if (rawEnd <= rawStart) {
            return null;
        }
        
        const existing = this.findHighlight(rawStart, rawEnd - rawStart);
        if (existing) {
            selection.removeAllRanges();
            return this.updateHighlight(existing, color);
        }
        
        const fragment = range.cloneContents();
        fragment.querySelectorAll('rt, rp').forEach(el => el.remove());
        const text = fragment.textContent;
        
        const textFurigana = this.collectSegments(rawStart, Array.from(text).length).map(segment => {
            const t = segment.node.textContent.slice(segment.start, segment.end);
            let rt = segment.node.parentElement.nextElementSibling;
            while (rt?.matches('rp')) {
                rt = rt.nextElementSibling;
            }
            return rt?.matches('rt') && rt.textContent ? `${t}(${rt.textContent})` : t;
        }).join('');
        
        selection.removeAllRanges();
        
        this.wrapHighlight({ id, color, offset: rawStart, text });
        window.hoshiReader.buildNodeOffsets();
        
        requestAnimationFrame(() => {
            document.body.style.transform = 'translateZ(0)';
            requestAnimationFrame(() => {
                document.body.style.transform = '';
            });
        });
        
        return { start, offset: rawStart, text, textFurigana: textFurigana !== text ? textFurigana : null };
    },
    
    findHighlight(offset, length) {
        for (const [id, entry] of this.highlights) {
            if (entry.offset === offset && entry.length === length) {
                return id;
            }
        }
        return null;
    },
    
    updateHighlight(id, color) {
        const entry = this.highlights.get(id);
        if (entry.color === color) {
            this.removeHighlight(id);
        } else {
            entry.color = color;
            entry.wrappers.forEach(wrapper => {
                wrapper.className = `hoshi-highlight hoshi-highlight-${color}`;
            });
        }
        return { id };
    },
    
    collectSegments(offset, length, filtered) {
        const end = offset + length;
        const segments = [];
        let cursor = 0;
        let segment = null;
        
        const flushSegment = () => {
            if (!segment) {
                return;
            }
            
            segments.push(segment);
            segment = null;
        };
        
        let node;
        const walker = window.hoshiReader.createWalker();
        while (cursor < end && (node = walker.nextNode())) {
            const text = node.textContent;
            let i = 0;
            while (i < text.length && cursor < end) {
                const char = String.fromCodePoint(text.codePointAt(i));
                const next = i + char.length;
                const matchable = !filtered || window.hoshiReader.isMatchableChar(char);
                const inside = matchable ? cursor >= offset : cursor > offset;
                
                if (inside) {
                    if (!segment || segment.node !== node) {
                        flushSegment();
                        segment = { node, start: i, end: next };
                    } else {
                        segment.end = next;
                    }
                }
                
                if (matchable) {
                    cursor += 1;
                }
                i = next;
            }
            flushSegment();
        }
        
        return segments;
    },
    
    wrapHighlight(highlight) {
        const { id, color, offset, text } = highlight;
        const length = typeof text === 'string'
            ? window.hoshiReader.countRawChars(text)
            : (highlight.length ?? 0);
        if (!length) {
            return;
        }
        const segments = this.collectSegments(offset, length);
        if (!segments.length) {
            return;
        }
        
        const range = document.createRange();
        const wrappers = [];
        for (let i = segments.length - 1; i >= 0; i--) {
            const s = segments[i];
            range.setStart(s.node, s.start);
            range.setEnd(s.node, s.end);
            
            const wrapper = document.createElement('span');
            wrapper.className = `hoshi-highlight hoshi-highlight-${color}`;
            wrapper.appendChild(range.extractContents());
            range.insertNode(wrapper);
            
            wrappers.push(wrapper);
        }
        wrappers.reverse();
        this.highlights.set(id, { color, offset, length, wrappers });
    },
    
    applyHighlights(highlights) {
        if (!highlights || !highlights.length) {
            return;
        }
        // Single-pass O(N + M) restoration across the whole document instead of O(N * M) rescans
        const items = highlights
            .map((h) => {
                const text = h.text ?? '';
                const length = window.hoshiReader.countRawChars(text);
                return {
                    id: h.id,
                    color: h.color,
                    offset: h.offset,
                    text,
                    length,
                    end: h.offset + length,
                    segments: [],
                };
            })
            .filter((item) => item.length > 0)
            .sort((a, b) => a.offset - b.offset || a.end - b.end);

        if (!items.length) {
            return;
        }

        // Separate non-overlapping highlights (fast O(N+M) single pass) from rare overlapping ones
        const primary = [];
        const overlapping = [];
        let lastEnd = -1;
        for (const item of items) {
            if (item.offset < lastEnd) {
                overlapping.push(item);
            } else {
                primary.push(item);
                lastEnd = item.end;
            }
        }

        const maxEnd = primary.reduce((m, item) => Math.max(m, item.end), 0);
        const active = [];
        let nextIdx = 0;
        let cursor = 0;
        let node;
        const walker = window.hoshiReader.createWalker();

        while (cursor < maxEnd && (node = walker.nextNode())) {
            const text = node.textContent;
            const nodeLen = window.hoshiReader.countRawChars(text);
            const nodeEnd = cursor + nodeLen;

            // Fast-skip whole text nodes that don't intersect any active or upcoming highlight
            while (nextIdx < primary.length && primary[nextIdx].end <= cursor) {
                nextIdx++;
            }
            if (!active.length && (nextIdx >= primary.length || primary[nextIdx].offset >= nodeEnd)) {
                cursor = nodeEnd;
                continue;
            }

            let i = 0;
            while (i < text.length && cursor < maxEnd) {
                while (nextIdx < primary.length && primary[nextIdx].offset <= cursor) {
                    if (primary[nextIdx].end > cursor) {
                        active.push({ item: primary[nextIdx], seg: null });
                    }
                    nextIdx++;
                }
                const cp = text.codePointAt(i);
                const next = i + (cp > 0xffff ? 2 : 1);

                for (let k = active.length - 1; k >= 0; k--) {
                    const slot = active[k];
                    if (cursor >= slot.item.end) {
                        if (slot.seg) {
                            slot.item.segments.push(slot.seg);
                            slot.seg = null;
                        }
                        active.splice(k, 1);
                        continue;
                    }
                    if (!slot.seg || slot.seg.node !== node) {
                        if (slot.seg) slot.item.segments.push(slot.seg);
                        slot.seg = { node, start: i, end: next };
                    } else {
                        slot.seg.end = next;
                    }
                }
                cursor += 1;
                i = next;
            }

            for (const slot of active) {
                if (slot.seg) {
                    slot.item.segments.push(slot.seg);
                    slot.seg = null;
                }
            }
        }

        for (const slot of active) {
            if (slot.seg) {
                slot.item.segments.push(slot.seg);
            }
        }

        // Wrap non-overlapping segments in reverse document order (guaranteed safe offsets)
        const allOps = [];
        for (const item of primary) {
            if (!item.segments.length) continue;
            const entry = { color: item.color, offset: item.offset, length: item.length, wrappers: [] };
            this.highlights.set(item.id, entry);
            for (const seg of item.segments) {
                allOps.push({ entry, seg });
            }
        }

        const range = document.createRange();
        for (let i = allOps.length - 1; i >= 0; i--) {
            const { entry, seg } = allOps[i];
            if (!seg.node.isConnected) continue;
            const maxLen = seg.node.textContent.length;
            if (seg.start > maxLen || seg.end > maxLen || seg.end <= seg.start) continue;
            range.setStart(seg.node, seg.start);
            range.setEnd(seg.node, seg.end);
            const wrapper = document.createElement('span');
            wrapper.className = `hoshi-highlight hoshi-highlight-${entry.color}`;
            wrapper.appendChild(range.extractContents());
            range.insertNode(wrapper);
            entry.wrappers.push(wrapper);
        }
        for (const item of primary) {
            const entry = this.highlights.get(item.id);
            if (entry) entry.wrappers.reverse();
        }
        // Apply rare overlapping highlights cleanly on the updated DOM
        for (const item of overlapping) {
            this.wrapHighlight(item);
        }
        window.hoshiReader.buildNodeOffsets();
    },
    
    removeHighlight(id) {
        const entry = this.highlights.get(id);
        if (!entry) {
            return;
        }
        
        window.hoshiReader.unwrap(entry.wrappers);
        this.highlights.delete(id);
        window.hoshiReader.buildNodeOffsets();
        
        requestAnimationFrame(() => {
            document.body.style.transform = 'translateZ(0)';
            requestAnimationFrame(() => {
                document.body.style.transform = '';
            });
        });
    },
    
    showSearchHighlight(offset, length) {
        if (!this.searchHighlight) {
            this.searchHighlight = new Highlight();
            CSS.highlights.set('hoshi-search', this.searchHighlight);
        }
        this.searchHighlight.clear();
        
        for (const segment of this.collectSegments(offset, length, true)) {
            const range = document.createRange();
            range.setStart(segment.node, segment.start);
            range.setEnd(segment.node, segment.end);
            this.searchHighlight.add(range);
        }
    },
    
    clearSearchHighlight() {
        this.searchHighlight?.clear();
    }
};
