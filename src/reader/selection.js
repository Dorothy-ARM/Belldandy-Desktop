//
//  selection.js
//  Hoshi Reader
//
//  Copyright © 2026 Manhhao.
//  SPDX-License-Identifier: GPL-3.0-or-later
//

// https://github.com/yomidevs/yomitan/blob/ddbe4a2c0bf778583b38962d4b0b85442dfa8f6a/ext/js/language/CJK-util.js#L19
const CJK_UNIFIED_IDEOGRAPHS_RANGE = [0x4e00, 0x9fff];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_A_RANGE = [0x3400, 0x4dbf];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_B_RANGE = [0x20000, 0x2a6df];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_C_RANGE = [0x2a700, 0x2b73f];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_D_RANGE = [0x2b740, 0x2b81f];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_E_RANGE = [0x2b820, 0x2ceaf];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_F_RANGE = [0x2ceb0, 0x2ebef];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_G_RANGE = [0x30000, 0x3134f];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_H_RANGE = [0x31350, 0x323af];
const CJK_UNIFIED_IDEOGRAPHS_EXTENSION_I_RANGE = [0x2ebf0, 0x2ee5f];
const CJK_COMPATIBILITY_IDEOGRAPHS_RANGE = [0xf900, 0xfaff];
const CJK_COMPATIBILITY_IDEOGRAPHS_SUPPLEMENT_RANGE = [0x2f800, 0x2fa1f];
const CJK_IDEOGRAPH_RANGES = [
    CJK_UNIFIED_IDEOGRAPHS_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_A_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_B_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_C_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_D_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_E_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_F_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_G_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_H_RANGE,
    CJK_UNIFIED_IDEOGRAPHS_EXTENSION_I_RANGE,
    CJK_COMPATIBILITY_IDEOGRAPHS_RANGE,
    CJK_COMPATIBILITY_IDEOGRAPHS_SUPPLEMENT_RANGE,
];

// https://github.com/yomidevs/yomitan/blob/ddbe4a2c0bf778583b38962d4b0b85442dfa8f6a/ext/js/language/CJK-util.js#L60
const FULLWIDTH_CHARACTER_RANGES = [
    [0xff10, 0xff19], // Fullwidth numbers
    [0xff21, 0xff3a], // Fullwidth upper case Latin letters
    [0xff41, 0xff5a], // Fullwidth lower case Latin letters
    
    [0xff01, 0xff0f], // Fullwidth punctuation 1
    [0xff1a, 0xff1f], // Fullwidth punctuation 2
    [0xff3b, 0xff3f], // Fullwidth punctuation 3
    [0xff5b, 0xff60], // Fullwidth punctuation 4
    [0xffe0, 0xffee], // Currency markers
];

// https://github.com/yomidevs/yomitan/blob/ddbe4a2c0bf778583b38962d4b0b85442dfa8f6a/ext/js/language/ja/japanese.js#L44
const JAPANESE_RANGES = [
    [0x3040, 0x309f], // Hiragana
    [0x30a0, 0x30ff], // Katakana
    
    ...CJK_IDEOGRAPH_RANGES, // CJK_IDEOGRAPH_RANGES
    
    [0xff66, 0xff9f], // Halfwidth katakana
    
    [0x30fb, 0x30fc], // Katakana punctuation
    [0xff61, 0xff65], // Kana punctuation
    
    [0x3000, 0x303f], // CJK_PUNCTUATION_RANGE
    ...FULLWIDTH_CHARACTER_RANGES, // FULLWIDTH_CHARACTER_RANGES
];

window.hoshiSelection = {
    selection: null,
    scanDelimiters: '。、！？…‥「」『』（）()【】〈〉《》〔〕｛｝{}［］[]：；:;，,.─\n\r',
    sentenceDelimiters: '。！？.!?\n\r',
    trailingSentenceChars: '。、！？」』）)】〉》〕｝}］]',
    brackets: {'「':'」', '『': '』', '（':'）', '(':')', '【':'】', '〈':'〉', '《':'》', '〔':'〕', '｛':'｝', '{':'}', '［':'］', '[':']'},
    
    isVertical() {
        return window.getComputedStyle(document.body).writingMode === "vertical-rl";
    },
    
    // https://github.com/yomidevs/yomitan/blob/ddbe4a2c0bf778583b38962d4b0b85442dfa8f6a/ext/js/language/ja/japanese.js#L307
    isCodePointJapanese(codePoint) {
        return JAPANESE_RANGES.some(([start, end]) => codePoint >= start && codePoint <= end);
    },
    
    isEnglishMode() {
        return window.hoshiContentLanguage === 'en';
    },

    isEnglishWordChar(char) {
        return !!char && /[A-Za-z0-9\u00C0-\u02AF\u1E00-\u1EFF'’\-]/.test(char);
    },

    isEnglishScanBoundary(char) {
        return !char || /[\n\r\t。、！？…‥「」『』（）()【】〈〉《》〔〕｛｝{}［］\[\]：；:;，,."“”„‟«»‹›—–!?/\\|@#$%^&*_+=~`<>]/.test(char);
    },

    isScanBoundary(char) {
        if (this.isEnglishMode()) {
            return this.isEnglishScanBoundary(char);
        }
        return /^[\s\u3000]$/.test(char) ||
        this.scanDelimiters.includes(char) ||
        (window.scanNonJapaneseText === false && !this.isCodePointJapanese(char.codePointAt(0)));
    },
    
    isFurigana(node) {
        const el = node.nodeType === Node.TEXT_NODE ? node.parentElement : node;
        return !!el?.closest('rt, rp');
    },
    
    revealFurigana(ruby) {
        const group = [ruby];
        for (const direction of ['previousSibling', 'nextSibling']) {
            let node = ruby[direction];
            while (node && (node.localName === 'ruby' ||
                            (node.nodeType === Node.TEXT_NODE && /^[\t\n\r ]*$/.test(node.nodeValue)))) {
                if (node.localName === 'ruby') {
                    group.push(node);
                }
                node = node[direction];
            }
        }
        group.forEach(el => el.classList.remove('furigana-hidden'));
    },
    
    findParagraph(node) {
        let el = node.nodeType === Node.TEXT_NODE ? node.parentElement : node;
        return el?.closest('p, .glossary-content, .expr-tag, li') || null;
    },
    
    createWalker(rootNode) {
        const root = rootNode || document.body;
        
        return document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
            acceptNode: (n) => {
                if (this.isFurigana(n)) return NodeFilter.FILTER_REJECT;
                if (n.parentElement?.closest?.('.bd-sense-pick, .bd-sense-dir-btn, #bd-sense-dir-overlay')) {
                    return NodeFilter.FILTER_REJECT;
                }
                return NodeFilter.FILTER_ACCEPT;
            }
        });
    },
    
    inCharRange(charRange, x, y) {
        const rects = charRange.getClientRects();
        if (rects.length) {
            for (const rect of rects) {
                if (x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom) {
                    return true;
                }
            }
            return false;
        }
        const rect = charRange.getBoundingClientRect();
        return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
    },
    
    getCaretRange(x, y) {
        if (document.caretPositionFromPoint) {
            const pos = document.caretPositionFromPoint(x, y);
            if (!pos) {
                return null;
            }
            
            const range = document.createRange();
            range.setStart(pos.offsetNode, pos.offset);
            range.collapse(true);
            return range;
        } else {
            const element = document.elementFromPoint(x, y);
            if (!element) {
                return null;
            }
            
            const container = element.closest('p, div, span, ruby, a') || document.body;
            const walker = this.createWalker(container);
            
            const range = document.createRange();
            let node;
            while (node = walker.nextNode()) {
                for (let i = 0; i < node.textContent.length; i++) {
                    range.setStart(node, i);
                    range.setEnd(node, i + 1);
                    if (this.inCharRange(range, x, y)) {
                        range.collapse(true);
                        return range;
                    }
                }
            }
            return document.caretRangeFromPoint(x, y);
        }
    },
    
    getCharacterAtPoint(x, y) {
        if (document.elementFromPoint(x, y) === document.documentElement) {
            return null;
        }
        
        const range = this.getCaretRange(x, y);
        if (!range) {
            return null;
        }
        
        const node = range.startContainer;
        if (node.nodeType !== Node.TEXT_NODE) {
            return null;
        }
        
        if (this.isFurigana(node)) {
            return null;
        }
        
        const text = node.textContent;
        const caret = range.startOffset;
        
        for (const offset of [caret, caret - 1, caret + 1]) {
            if (offset < 0 || offset >= text.length) {
                continue;
            }
            const code = text.charCodeAt(offset);
            // Adjust low surrogate back to its high surrogate start
            const start = (code >= 0xdc00 && code <= 0xdfff && offset > 0) ? offset - 1 : offset;
            const cp = text.codePointAt(start);
            const step = cp > 0xffff ? 2 : 1;
            const ch = String.fromCodePoint(cp);
            
            const charRange = document.createRange();
            charRange.setStart(node, start);
            charRange.setEnd(node, Math.min(text.length, start + step));
            if (this.inCharRange(charRange, x, y)) {
                if (this.isScanBoundary(ch)) {
                    return null;
                }
                return { node, offset: start };
            }
        }
        
        return null;
    },
    
    getEnglishSentence(startNode, startOffset) {
        const container = this.findParagraph(startNode) || document.body;
        const walker = this.createWalker(container);
        let full = '';
        let hitPos = 0;
        let found = false;
        let n;
        while ((n = walker.nextNode())) {
            const val = n.textContent || '';
            if (n === startNode) {
                hitPos = full.length + startOffset;
                found = true;
            }
            full += val;
        }
        if (!found) {
            return { sentence: '', clozeOffset: 0 };
        }
        // Normalize soft source line wraps to single spaces while preserving hitPos.
        let norm = '';
        let normHit = 0;
        let prevSpace = false;
        for (let i = 0; i < full.length; i++) {
            if (i === hitPos) normHit = norm.length;
            const ch = full[i];
            if (ch === '\r' || ch === '\n' || ch === '\t' || ch === ' ') {
                if (!prevSpace && norm.length > 0) {
                    norm += ' ';
                    prevSpace = true;
                }
            } else {
                norm += ch;
                prevSpace = false;
            }
        }
        if (hitPos >= full.length) normHit = norm.length;
        const abbrevRe = /\b(?:Mr|Mrs|Ms|Mx|Dr|Prof|Rev|Capt|Lt|Gen|St|e\.g|i\.e|a\.m|p\.m|U\.S|U\.K)$/i;
        const isSentenceEnd = (idx) => {
            const ch = norm[idx];
            if (ch !== '.' && ch !== '!' && ch !== '?') return false;
            if (ch === '.' && abbrevRe.test(norm.slice(Math.max(0, idx - 12), idx))) return false;
            // Skip ellipses middle dots
            if (ch === '.' && norm[idx + 1] === '.') return false;
            let afterIdx = idx + 1;
            while (afterIdx < norm.length && /["”’'\)\]]/.test(norm[afterIdx])) afterIdx++;
            if (afterIdx < norm.length && !/\s/.test(norm[afterIdx])) return false;
            // Keep quoted dialogue tags attached ("Wait!" he said.)
            const nextWord = norm.slice(afterIdx).trimStart();
            if (/^[a-z]/.test(nextWord)) return false;
            return true;
        };
        let sentStart = 0;
        for (let i = normHit - 1; i >= 0; i--) {
            if (isSentenceEnd(i)) {
                let s = i + 1;
                while (s < norm.length && /["”’'\)\]\s]/.test(norm[s])) s++;
                sentStart = s;
                break;
            }
        }
        let sentEnd = norm.length;
        for (let i = normHit; i < norm.length; i++) {
            if (isSentenceEnd(i)) {
                let e = i + 1;
                while (e < norm.length && /["”’'\)\]]/.test(norm[e])) e++;
                sentEnd = e;
                break;
            }
        }
        const rawSlice = norm.slice(sentStart, sentEnd);
        const leadTrim = rawSlice.length - rawSlice.trimStart().length;
        const sentence = rawSlice.trim();
        const clozeOffset = Math.max(0, normHit - sentStart - leadTrim);
        return { sentence, clozeOffset };
    },

    getSentence(startNode, startOffset) {
        if (this.isEnglishMode()) {
            return this.getEnglishSentence(startNode, startOffset);
        }
        const container = this.findParagraph(startNode) || document.body;
        const walker = this.createWalker(container);
        
        walker.currentNode = startNode;
        const partsBefore = [];
        let node = startNode;
        let limit = startOffset;
        
        while (node) {
            const text = node.textContent;
            let foundStart = false;
            for (let i = limit - 1; i >= 0; i--) {
                if (this.sentenceDelimiters.includes(text[i])) {
                    partsBefore.push(text.slice(i + 1, limit));
                    foundStart = true;
                    break;
                }
            }
            
            if (foundStart) {
                break;
            }
            
            partsBefore.push(text.slice(0, limit));
            node = walker.previousNode();
            if (node) limit = node.textContent.length;
        }
        
        walker.currentNode = startNode;
        const partsAfter = [];
        node = startNode;
        let start = startOffset;
        
        while (node) {
            const text = node.textContent;
            let foundEnd = false;
            
            for (let i = start; i < text.length; i++) {
                if (this.sentenceDelimiters.includes(text[i])) {
                    let end = i + 1;
                    
                    while (end < text.length) {
                        if (!this.trailingSentenceChars.includes(text[end])) break;
                        end += 1;
                    }
                    partsAfter.push(text.slice(start, end));
                    foundEnd = true;
                    break;
                }
            }
            
            if (foundEnd) {
                break;
            }
            
            partsAfter.push(text.slice(start));
            
            node = walker.nextNode();
            start = 0;
        }
        
        const prefix = partsBefore.reverse().join('');
        const raw = prefix + partsAfter.join('');
        let sentence = raw.trim();

        const closeBrackets = new Set(Object.values(this.brackets));
        const openBrackets = new Set(Object.keys(this.brackets));
        let stack = [];
        let unmatchedClose = [];
        
        for (let i = 0; i < sentence.length; i++) {
            const ch = sentence[i];
            if (openBrackets.has(ch)) {
                stack.push(ch);
            } else if (closeBrackets.has(ch)) {
                if (stack.length > 0 && this.brackets[stack[stack.length-1]] === ch) {
                    stack.pop();
                } else {
                    unmatchedClose.push(ch);
                }
            }
        }
        
        let startSlice = 0;
        while (stack.length > 0 && startSlice < sentence.length - 1) {
            // Stack consists of unmatched open brackets arranged from start to end
            if (stack[0] === sentence[startSlice]) {
                stack.shift();
            } else break;
            startSlice++;
        }
        
        let endSlice = sentence.length - 1;
        let endIdx = sentence.length - 1;
        while (unmatchedClose.length > 0 && endIdx > startSlice) {
            if (unmatchedClose[unmatchedClose.length - 1] === sentence[endIdx]) {
                unmatchedClose.pop();
                endSlice = endIdx - 1;
                // sentenceDelimiters used as trailingSentenceDelimiters as it does not have any overlap with brackets
            } else if (!this.sentenceDelimiters.includes(sentence[endIdx])) break;
            endIdx--;
        }

        const sliced = sentence.slice(startSlice, endSlice + 1);
        const rawSelectionOffset = prefix.length;
        const rawSentenceStart =
        (raw.length - raw.trimStart().length) +
        startSlice +
        (sliced.length - sliced.trimStart().length);
        const clozeOffset = rawSelectionOffset - rawSentenceStart;
        return { sentence: sliced.trim(), clozeOffset };
    },
    
    resolveLookupStart(rawHit) {
        if (!rawHit) {
            return null;
        }
        if (!this.isEnglishMode()) {
            return rawHit;
        }
        let node = rawHit.node;
        let offset = rawHit.offset;
        const initialText = node.textContent || '';
        if (/\s/.test(initialText[offset] || '')) {
            return null;
        }
        const container = this.findParagraph(node) || document.body;
        const walker = this.createWalker(container);
        walker.currentNode = node;
        while (true) {
            const txt = node.textContent || '';
            while (offset > 0 && this.isEnglishWordChar(txt[offset - 1])) {
                offset--;
            }
            if (offset > 0) {
                break;
            }
            const prev = walker.previousNode();
            if (!prev) {
                break;
            }
            const prevText = prev.textContent || '';
            if (!prevText.length || !this.isEnglishWordChar(prevText[prevText.length - 1])) {
                break;
            }
            node = prev;
            offset = prevText.length;
        }
        const txt = node.textContent || '';
        while (offset < txt.length && /^['’\-]$/.test(txt[offset])) {
            offset++;
        }
        if (offset >= txt.length) {
            return null;
        }
        return { node, offset };
    },

    splitSentencesWithOffsets(text, isEnglish) {
        if (!text) return [];
        const parts = [];
        if (isEnglish) {
            const abbrevRe = /\b(?:Mr|Mrs|Ms|Mx|Dr|Prof|Rev|Capt|Lt|Gen|St|e\.g|i\.e|a\.m|p\.m|U\.S|U\.K)$/i;
            let start = 0;
            for (let i = 0; i < text.length; i++) {
                const ch = text[i];
                if (ch !== '.' && ch !== '!' && ch !== '?') continue;
                if (ch === '.' && abbrevRe.test(text.slice(Math.max(0, i - 12), i))) continue;
                if (ch === '.' && text[i + 1] === '.') continue;
                let end = i + 1;
                while (end < text.length && /["”’'\)\]]/.test(text[end])) end++;
                if (end < text.length && !/\s/.test(text[end])) continue;
                const nextWord = text.slice(end).trimStart();
                if (/^[a-z]/.test(nextWord)) continue;
                const seg = text.slice(start, end).replace(/\s+/g, ' ').trim();
                if (seg) parts.push({ text: seg, start, end });
                start = end;
            }
            const tail = text.slice(start).replace(/\s+/g, ' ').trim();
            if (tail) parts.push({ text: tail, start, end: text.length });
            return parts;
        }
        let start = 0;
        for (let i = 0; i < text.length; i++) {
            const ch = text[i];
            if (ch === '\n' || ch === '\r') {
                const seg = text.slice(start, i).trim();
                if (seg) parts.push({ text: seg, start, end: i });
                start = i + 1;
                continue;
            }
            if (!this.sentenceDelimiters.includes(ch)) continue;
            let end = i + 1;
            while (end < text.length && this.trailingSentenceChars.includes(text[end])) end++;
            const seg = text.slice(start, end).trim();
            if (seg) parts.push({ text: seg, start, end });
            start = end;
        }
        const tail = text.slice(start).trim();
        if (tail) parts.push({ text: tail, start, end: text.length });
        return parts;
    },

    blockTextWithoutFurigana(el, targetNode = null, targetOffset = 0) {
        if (!el) return { text: '', hitOffset: -1 };
        const walker = this.createWalker(el);
        let out = '';
        let hitOffset = -1;
        let n;
        while ((n = walker.nextNode())) {
            const s = n.textContent || '';
            if (targetNode && n === targetNode) {
                hitOffset = out.length + Math.min(targetOffset, s.length);
            }
            out += s;
        }
        return { text: out, hitOffset };
    },

    isLeafTextBlock(el) {
        if (!el || el.nodeType !== Node.ELEMENT_NODE) return false;
        const tag = (el.localName || el.tagName || '').toLowerCase();
        if (!/^(p|li|blockquote|div|h1|h2|h3|h4|h5|h6)$/.test(tag)) return false;
        if (el.closest('rt, rp, script, style, noscript')) return false;
        return !el.querySelector('p, li, blockquote, h1, h2, h3, h4, h5, h6, div');
    },

    adjacentLeafBlocks(para, direction, maxBlocks = 6) {
        const boundary = para.closest('hoshi-section, [data-chapter], section, article') || document.body;
        const found = [];
        let cur = para;
        let steps = 0;
        const MAX_STEPS = 120;
        while (cur && cur !== boundary && found.length < maxBlocks && steps < MAX_STEPS) {
            steps++;
            const sibling = direction < 0 ? cur.previousElementSibling : cur.nextElementSibling;
            if (!sibling) {
                cur = cur.parentElement;
                continue;
            }
            const stack = [sibling];
            while (stack.length > 0 && found.length < maxBlocks && steps < MAX_STEPS) {
                steps++;
                const el = stack.pop();
                if (!el || el.nodeType !== Node.ELEMENT_NODE) continue;
                if (this.isLeafTextBlock(el)) {
                    // Skip blank spacer paragraphs like <p><br/></p> so they never starve context
                    if ((el.textContent || '').trim().length > 0) {
                        found.push(el);
                    }
                    continue;
                }
                const children = el.children;
                if (!children || !children.length) continue;
                if (direction < 0) {
                    for (let i = 0; i < children.length; i++) stack.push(children[i]);
                } else {
                    for (let i = children.length - 1; i >= 0; i--) stack.push(children[i]);
                }
            }
            cur = sibling;
        }
        return found;
    },

    getContextSentences(startNode, startOffset, currentSentence, maxNeighbors = 3) {
        if (!window.hoshiReader || !currentSentence) {
            return { prevSentences: [], nextSentences: [] };
        }
        const isEnglish = this.isEnglishMode();
        const para = this.findParagraph(startNode);
        if (!para || para === document.body) {
            return { prevSentences: [], nextSentences: [] };
        }

        const { text: paraText, hitOffset } = this.blockTextWithoutFurigana(para, startNode, startOffset);
        const curSentences = this.splitSentencesWithOffsets(paraText, isEnglish);
        let curIdx = -1;
        if (hitOffset >= 0) {
            // Use exclusive end [start, end) so clicking the first character of a sentence
            // right after a period matches that sentence rather than the previous one.
            curIdx = curSentences.findIndex((s) => hitOffset >= s.start && hitOffset < s.end);
            if (curIdx < 0) {
                curIdx = curSentences.findIndex((s) => hitOffset >= s.start && hitOffset <= s.end);
            }
        }
        if (curIdx < 0) {
            const needle = currentSentence.replace(/\s+/g, isEnglish ? ' ' : '').trim();
            curIdx = curSentences.findIndex((s) => s.text === needle || s.text.includes(needle));
        }
        if (curIdx < 0) {
            return { prevSentences: [], nextSentences: [] };
        }

        const prevSentences = [];
        for (let i = curIdx - 1; i >= 0 && prevSentences.length < maxNeighbors; i--) {
            prevSentences.unshift(curSentences[i].text);
        }
        if (prevSentences.length < maxNeighbors) {
            for (const block of this.adjacentLeafBlocks(para, -1, 6)) {
                const list = this.splitSentencesWithOffsets(this.blockTextWithoutFurigana(block).text, isEnglish);
                for (let i = list.length - 1; i >= 0 && prevSentences.length < maxNeighbors; i--) {
                    prevSentences.unshift(list[i].text);
                }
                if (prevSentences.length >= maxNeighbors) break;
            }
        }

        const nextSentences = [];
        for (let i = curIdx + 1; i < curSentences.length && nextSentences.length < maxNeighbors; i++) {
            nextSentences.push(curSentences[i].text);
        }
        if (nextSentences.length < maxNeighbors) {
            for (const block of this.adjacentLeafBlocks(para, 1, 6)) {
                const list = this.splitSentencesWithOffsets(this.blockTextWithoutFurigana(block).text, isEnglish);
                for (let i = 0; i < list.length && nextSentences.length < maxNeighbors; i++) {
                    nextSentences.push(list[i].text);
                }
                if (nextSentences.length >= maxNeighbors) break;
            }
        }

        return { prevSentences, nextSentences };
    },

    selectText(x, y, maxLength, scanLinks = false) {
        const el = document.elementFromPoint(x, y);
        if (!scanLinks && el?.closest('a')) {
            return 'link'
        }
        if (el?.closest('img, image, .blur-wrapper')) {
            return 'image'
        }
        
        const furigana = el?.closest('ruby.furigana-hidden');
        if (furigana) {
            this.revealFurigana(furigana);
            this.clearSelection();
            return 'furigana';
        }
        
        const hit = this.resolveLookupStart(this.getCharacterAtPoint(x, y));
        
        if (!hit) {
            return null;
        }

        if (this.selection &&
            hit.node === this.selection.startNode &&
            hit.offset === this.selection.startOffset) {
            return this.selection.text;
        }

        this.selection = null;

        const container = this.findParagraph(hit.node) || document.body;
        const walker = this.createWalker(container);
        
        let text = '';
        let node = hit.node;
        let offset = hit.offset;
        let ranges = [];
        
        walker.currentNode = node;
        while (text.length < maxLength && node) {
            const content = node.textContent;
            const start = offset;
            
            while (offset < content.length && text.length < maxLength) {
                const cp = content.codePointAt(offset);
                const step = cp > 0xffff ? 2 : 1;
                const char = String.fromCodePoint(cp);
                if (this.isScanBoundary(char)) {
                    break;
                }
                text += char;
                offset += step;
            }
            
            if (offset > start) {
                ranges.push({ node, start, end: offset });
            }
            
            if (offset < content.length || text.length >= maxLength) {
                break;
            }
            
            node = walker.nextNode();
            offset = 0;
        }
        
        if (!text) {
            return null;
        }
        
        this.selection = {
            startNode: hit.node,
            startOffset: hit.offset,
            ranges,
            text
        };
        
        const { sentence, clozeOffset } = this.getSentence(hit.node, hit.offset);
        const { prevSentences, nextSentences } = this.getContextSentences(hit.node, hit.offset, sentence, 3);
        const normalizedOffset = window.hoshiReader ? this.getNormalizedOffset(hit.node, hit.offset) : null;
        webkit.messageHandlers.textSelected.postMessage({
            text,
            sentence,
            prevSentences,
            nextSentences,
            rect: this.getSelectionRect(x, y),
            normalizedOffset,
            clozeOffset
        });
        
        return text;
    },
    
    getSelectionRect(x, y) {
        if (!this.selection?.ranges.length) {
            return null;
        }
        
        const first = this.selection.ranges[0];
        const range = document.createRange();
        range.setStart(first.node, first.start);
        range.setEnd(first.node, first.start + 1);
        
        const rects = Array.from(range.getClientRects());
        const rect = rects.find(rect => x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom) ?? range.getBoundingClientRect();
        return {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height
        };
    },
    
    highlightSelection(charCount) {
        if (!this.selection?.ranges.length) {
            return;
        }
        
        const selection = window.getSelection();
        if (!selection) {
            return;
        }

        let startPoint = null;
        let endPoint = null;
        let remaining = charCount;

        for (const r of this.selection.ranges) {
            if (remaining <= 0) {
                break;
            }

            let endOffset = r.start;
            while (endOffset < r.end && remaining > 0) {
                const char = String.fromCodePoint(r.node.textContent.codePointAt(endOffset));
                endOffset += char.length;
                remaining--;
            }

            if (endOffset > r.start) {
                startPoint ??= { node: r.node, offset: r.start };
                endPoint = { node: r.node, offset: endOffset };
            }
        }

        if (startPoint && endPoint) {
            const range = document.createRange();
            range.setStart(startPoint.node, startPoint.offset);
            range.setEnd(endPoint.node, endPoint.offset);
            selection.removeAllRanges();
            selection.addRange(range);
        }
    },
    
    getNormalizedOffset(targetNode, offset) {
        let count = window.hoshiReader.nodeStartOffsets.get(targetNode) ?? 0;
        const text = targetNode.textContent;
        for (let i = 0; i < offset;) {
            const char = String.fromCodePoint(text.codePointAt(i));
            if (window.hoshiReader.isMatchableChar(char)) {
                count++;
            }
            i += char.length;
        }
        return count;
    },
    
    clearSelection() {
        window.getSelection()?.removeAllRanges();
        CSS.highlights?.get('hoshi-selection')?.clear();
        this.selection = null;
    }
};

let lastHasSelection = false;
document.addEventListener('selectionchange', () => {
    const s = getSelection();
    const hasSelection = !!s && !s.isCollapsed;
    if (hasSelection === lastHasSelection) return;
    lastHasSelection = hasSelection;
    try { window.webkit?.messageHandlers?.selectionState?.postMessage(hasSelection); } catch {}
});
