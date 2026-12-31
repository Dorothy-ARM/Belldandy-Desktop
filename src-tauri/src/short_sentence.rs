//! Conservative subset of Belldandy Android's EnglishShortSentenceExtractor.
//! All indices after resolving the webview's UTF-16 offset are UTF-8 byte indices.
use regex::Regex;
use std::sync::LazyLock;

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"[\p{L}\p{N}][\p{L}\p{N}\p{M}]*(?:['’\-][\p{L}\p{N}][\p{L}\p{N}\p{M}]*)*"
).unwrap());
static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[,;:—–]|--").unwrap());
static QUOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""[^"]+"|“[^”]+”"#).unwrap());

static CONDITIONAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?ix)^[^\p{L}\p{N}]*(?:(?:and|but|or)\s+)?(?:
        (?:(?:only|just|not|even|still|also|except|[a-z]+ly)\s+)?(?:if|unless|provided|providing|whether)
        |except\s+when|(?:as|so)\s+long|in\s+case|on\s+condition|suppos(?:e|ing)
    )\b"
).unwrap());

// Record byte spans through the closing conjunction. Test the cut *before*
// stripping a coordinator, so ", but she..." cannot hide a broken pair.
fn paired_spans(scope: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = Vec::new();
    let mut open = std::collections::HashMap::new();
    let mut previous = String::new();
    for token in WORD.find_iter(scope) {
        let word = token.as_str().to_ascii_lowercase();
        if let Some(start) = open.remove(word.as_str()) {
            spans.push(start..token.end());
        }
        let close = match word.as_str() {
            "only" if previous == "not" => "but",
            "sooner" if previous == "no" => "than",
            "either" | "whether" => "or",
            "neither" => "nor",
            "both" => "and",
            "so" | "such" => "that",
            _ => "",
        };
        if !close.is_empty() {
            open.entry(close).or_insert(token.start());
        }
        previous = word;
    }
    spans
}

fn predicate(words: &[String]) -> bool {
    words.windows(2).any(|pair| {
        let prev = pair[0].as_str();
        let word = pair[1].as_str();
        if matches!(prev, "to"|"a"|"an"|"the"|"of"|"in"|"by"|"for"|"from"|"with") { return false; }
        AUXILIARIES_AND_MODALS.contains(&word)
            || UNAMBIGUOUS_FINITE_VERBS.contains(&word)
            || (word.len()>3 && word.ends_with("ed") && !NON_VERB_ED_WORDS.contains(&word))
            || (matches!(prev,"i"|"you"|"we"|"they") && BASE_FORM_VERBS.contains(&word))
            || word.ends_with("n't") || word.ends_with("n’t")
    })
}

fn clause(text: &str, total: usize) -> bool {
    let words: Vec<_> = WORD.find_iter(text).map(|m| m.as_str().to_lowercase()).collect();
    let n = words.len();
    let max = match total {0..30 => 16,30..35 => 18,_ => 22};
    if n < 6 || n > max || total-n < 6 || n*4 > total*3 {return false;}
    let first = words[0].as_str();
    if ALWAYS_FORBIDDEN_STARTS.contains(&first) || TRIMMED_FORBIDDEN_STARTS.contains(&first)
        || matches!(first, "when"|"before"|"after"|"whether"|"once"|"where"|"even")
        || SIMPLE_PREPOSITION_OPENERS.contains(&first) || FORBIDDEN_ENDS.contains(&words[n-1].as_str())
        || (!SUBJECT_PRONOUNS_AND_DETERMINERS.contains(&first) && !text.starts_with(char::is_uppercase))
        || text.contains(['“','”','"','(',')','[',']']) {
        return false;
    }
    predicate(&words)
}

fn escape(s: &str) -> String {
    s.replace('&',"&amp;").replace('<',"&lt;").replace('>',"&gt;")
}

fn render(text: &str, at: usize, len: usize) -> String {
    let mut normalized = text.to_owned();
    normalized[..text.chars().next().unwrap().len_utf8()].make_ascii_uppercase();
    let (before,rest) = normalized.split_at(at);
    let (word,after) = rest.split_at(len);
    let stop = if text.ends_with(['.','!','?','…']) {""} else {"."};
    format!("{}<b>{}</b>{}{stop}",escape(before),escape(word),escape(after))
}

pub fn extract(sentence: &str, matched: &str, offset: Option<i64>) -> String {
    short_clause(sentence,matched,offset).unwrap_or_default()
}

fn short_clause(sentence: &str, matched: &str, offset: Option<i64>) -> Option<String> {
    if matched.trim().is_empty() {return None;}
    let start = if let Some(offset) = offset {
        let pos = crate::anki::utf16_to_byte(sentence,offset.try_into().ok()?)?;
        if !sentence[pos..].starts_with(matched) {return None;}
        pos
    } else {
        let pos = sentence.find(matched)?;
        if sentence[pos+matched.chars().next()?.len_utf8()..].contains(matched) {return None;}
        pos
    };
    let end = start + matched.len();
    let tokens: Vec<_> = WORD.find_iter(sentence).collect();
    let total = tokens.len();
    if total <= 18 || !tokens.iter().any(|m|m.start()==start) || !tokens.iter().any(|m|m.end()==end) {return None;}

    let (mut left,mut right) = (0,sentence.len());
    let quotes: Vec<_> = QUOTE.find_iter(sentence).collect();
    if let Some(quote) = quotes.iter().find(|q|q.start()<start && q.end()>=end) {
        // Interrupted dialogue cannot safely be split into two utterances.
        if quotes.len()>1 {return None;}
        left = quote.start()+quote.as_str().chars().next()?.len_utf8();
        right = quote.end()-quote.as_str().chars().last()?.len_utf8();
        if sentence[left..right].trim_start().starts_with(char::is_lowercase) {return None;}
    }
    let scope = &sentence[left..right];
    if CONDITIONAL.is_match(scope) {
        return None;
    }
    let pairs = paired_spans(scope);
    let mut starts = vec![left];
    let mut ends = vec![right];
    let mut depth = 0usize;
    let mut last = left;
    for boundary in BOUNDARY.find_iter(scope) {
        let (a,b) = (left+boundary.start(),left+boundary.end());
        for c in sentence[last..a].chars() {
            match c {'('|'['|'{' => depth+=1, ')'|']'|'}' => depth=depth.saturating_sub(1), _=>{}}
        }
        last=b;
        if depth>0 || quotes.iter().any(|q|q.start()>=left && q.start()<a && a<q.end()) {continue;}
        if pairs.iter().any(|pair| pair.contains(&boundary.start())) { continue; }
        let before = &sentence[left..a];
        let after = &sentence[b..right];
        if (before.ends_with(|c:char|c.is_ascii_digit()) && after.starts_with(|c:char|c.is_ascii_digit()))
            || after.starts_with("//") {continue;}
        let Some(next) = WORD.find(after) else {continue;};
        let word = next.as_str().to_ascii_lowercase();
        let coord = matches!(word.as_str(),"and"|"but"|"yet"|"so"|"or");
        if b<=start {
            let pos = if coord {b+next.end()} else {b};
            if pos<=start { starts.push(pos); }
        } else if a>=end {
            if boundary.as_str()=="," && !(coord || word.ends_with("ing")
                || matches!(word.as_str(),"which"|"who"|"whose"|"where"|"while"|"although"|"when"|"as"|"before"|"after")) {continue;}
            if !CONDITIONAL.is_match(after) {
                ends.push(a);
            }
        }
    }
    // Prefer the closest valid boundaries, never invent words or truncate a word window.
    ends.sort_unstable();
    for &a in starts.iter().rev().take(16) {
        for &b in ends.iter().take(24) {
            let raw = &sentence[a..b];
            let text = raw.trim_start().trim_end_matches(|c:char|c.is_whitespace() || ",;:—–".contains(c));
            let pos = a+raw.len()-raw.trim_start().len();
            if pos<=start && pos+text.len()>=end && clause(text,total) {
                return Some(render(text,start-pos,matched.len()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    const LONG:&str="Although the weather was getting worse and everyone else had already returned home, she refused to abandon her search for the missing child.";
    const EXPECTED:&str="She <b>refused</b> to abandon her search for the missing child.";

    #[test]
    fn leading_clause_quote_and_trailing_participle() {
        assert_eq!(extract(LONG,"refused",None),EXPECTED);
        let s="He leaned forward across the narrow wooden table after checking the corridor twice and whispered quietly, “She refused to abandon her search for the missing child.”";
        assert_eq!(extract(s,"refused",None),EXPECTED);
        let s="She refused to abandon her search for the missing child, glancing nervously toward the dark trees beyond the flooded wooden bridge in the freezing rain.";
        assert_eq!(extract(s,"refused",None),EXPECTED);
    }

    #[test]
    fn threshold_and_ambiguity() {
        let s="The rain was falling steadily over the valley; she refused to abandon her search for the missing child.";
        assert_eq!(extract(s,"refused",None),"");
        assert_eq!(extract(&s.replace("the valley","the quiet valley"),"refused",None),EXPECTED);
        for (term,offset) in [("arch",None),("refused",Some(1)),("the",None),("",None)] {
            assert_eq!(extract(LONG,term,offset),"");
        }
        assert_eq!(extract(&LONG.replace("Although","If"),"refused",None),"");
    }

    #[test]
    fn never_sever_a_correlative_pair() {
        for (open, close) in [
            ("not only", "but"), ("either", "or"), ("neither", "nor"),
            ("both", "and"), ("so", "that"), ("such", "that"),
        ] {
            let sentence = format!("She had {open} carefully reviewed the long report from the committee — {close} they decided to publish the final results before the meeting.");
            for target in ["reviewed", "decided"] {
                assert_eq!(extract(&sentence, target, None), "", "{sentence}");
            }
        }
        let s = "She had already carefully checked both doors and windows — they decided to publish the final results before the meeting.";
        assert!(!extract(s, "decided", None).is_empty());
    }

    #[test]
    fn all_right_cuts_keep_trailing_conditions() {
        for tail in ["only if", "unless", "even if", "as long as", "provided that",
                     "precisely if", "on condition that", "in case", "but only if"] {
            for separator in [" — ", "; ", ": ", ", "] {
                let sentence = format!("She agreed to continue her search for the missing child{separator}{tail} the rescue team could guarantee the safety of every volunteer.");
                assert_eq!(extract(&sentence, "agreed", None), "", "{sentence}");
            }
        }
    }

    #[test]
    fn repeated_word_requires_precise_utf16_offset() {
        let s="🌧 We refused to believe that there was no one left in the village; she refused to abandon her search for the missing child.";
        assert_eq!(extract(s,"refused",None),"");
        let offset=s[..s.rfind("refused").unwrap()].encode_utf16().count();
        assert_eq!(extract(s,"refused",Some(offset as i64)),EXPECTED);
    }
}

// Predicate and boundary vocabulary from EnglishShortSentenceExtractor.kt.
const UNAMBIGUOUS_FINITE_VERBS: &[&str] = &["becomes","became","begins","began","breaks","broke","brings","brought","builds","built","buys","bought","catches","caught","chooses","chose","comes","came","deals","dealt","draws","drew","drinks","drank","drives","drove","eats","ate","falls","fell","feels","felt","fights","fought","finds","found","flies","flew","forgets","forgot","forgave","froze","gets","got","gives","gave","goes","went","grows","grew","hangs","hung","hears","heard","hides","hid","holds","held","hurts","keeps","kept","knows","knew","lays","laid","leads","led","leans","leant","leaps","leapt","leaves","left","lends","lent","lets","lies","lit","loses","lost","makes","made","means","meant","meets","met","pays","paid","puts","reads","rides","rode","rings","rang","rises","rose","runs","ran","says","said","sees","saw","seeks","sought","sells","sold","sends","sent","sets","shakes","shook","shines","shone","shoots","shot","shows","shuts","sings","sang","sinks","sank","sits","sat","sleeps","slept","slides","slid","speaks","spoke","spends","spent","spins","spun","spreads","springs","sprang","stands","stood","steals","stole","sticks","stuck","stings","stung","strikes","struck","swears","swore","sweeps","swept","swims","swam","swings","swung","takes","took","teaches","taught","tears","tore","tells","told","thinks","thought","throws","threw","understands","understood","wakes","woke","wears","wore","weeps","wept","wins","won","winds","wound","writes","wrote","wants","needs","likes","loves","hates","seems","looks","turns","tries","uses","works","calls","asks","moves","lives","believes","remembers","hopes","waits","watches","opens","closes","stops","starts","follows","helps","happens","appears","remains","refuses","agrees","decides"];
const BASE_FORM_VERBS: &[&str] = &["become","begin","break","bring","build","buy","catch","choose","come","cost","cut","deal","draw","drink","drive","eat","fall","feel","fight","find","fly","forget","forgive","freeze","get","give","go","grow","hang","hear","hide","hit","hold","hurt","keep","know","lay","lead","lean","leap","leave","lend","let","lie","light","lose","make","mean","meet","pay","put","read","ride","ring","rise","run","say","see","seek","sell","send","set","shake","shine","shoot","show","shut","sing","sink","sit","sleep","slide","speak","spend","spin","split","spread","spring","stand","steal","stick","sting","strike","swear","sweep","swim","swing","take","teach","tear","tell","think","throw","understand","wake","wear","weep","win","wind","write","want","need","like","love","hate","seem","look","turn","try","use","work","call","ask","move","live","believe","remember","hope","wait","watch","open","close","stop","start","follow","help","happen","appear","remain","refuse","agree","decide","list"];
const AUXILIARIES_AND_MODALS: &[&str] = &["am","is","are","was","were","have","has","had","do","does","did","will","would","shall","should","can","could","may","might","must","cannot","ought"];
const FORBIDDEN_ENDS: &[&str] = &["the","a","an","my","your","his","her","its","our","their","this","that","these","those","and","but","or","nor","yet","so","to","of","in","on","at","for","with","by","from","into","onto","upon","about","between","among","through","during","without","against","under","over","toward","towards","is","am","are","was","were","be","been","being","have","has","had","do","does","did","will","would","shall","should","can","could","may","might","must","not","very","quite","rather","just","almost","even","only","still","also","said","asked","replied","told","which","who","whom","whose","where","when","whether","if","as","than"];
const ALWAYS_FORBIDDEN_STARTS: &[&str] = &["and","but","or","nor","yet","so","which","who","whom","whose","than","of","also","else"];
const TRIMMED_FORBIDDEN_STARTS: &[&str] = &["that","then","to","because","although","though","unless","until","while","whereas","if","since","as","however","therefore","otherwise","nevertheless","meanwhile","furthermore","moreover","instead","either","neither","too"];
const NON_VERB_ED_WORDS: &[&str] = &["red","bed","shed","sled","hundred","naked","wicked","sacred","beloved","crooked","ragged","jagged","rugged","wretched","aged","dogged","learned","hatred","kindred","biped","quadruped","indeed","seed","need","speed","reed","weed","deed","feed","greed","creed","bleed","breed","steed","tweed","freed"];
const SUBJECT_PRONOUNS_AND_DETERMINERS: &[&str] = &["i","you","he","she","it","we","they","there","here","this","that","these","those","the","a","an","my","your","his","her","its","our","their","no","none","neither","both","all","some","any","every","each","many","most","few","several","someone","somebody","something","everyone","everybody","everything","anyone","anybody","anything","nobody","nothing","one","two","three","four","five","six","seven","eight","nine","ten","i'm","i’m","i've","i’ve","i'd","i’d","i'll","i’ll","he's","he’s","he'd","he’d","he'll","he’ll","she's","she’s","she'd","she’d","she'll","she’ll","it's","it’s","it'd","it’d","it'll","it’ll","we're","we’re","we've","we’ve","we'd","we’d","we'll","we’ll","they're","they’re","they've","they’ve","they'd","they’d","they'll","they’ll","you're","you’re","you've","you’ve","you'd","you’d","you'll","you’ll","there's","there’s","that's","that’s"];
const SIMPLE_PREPOSITION_OPENERS: &[&str] = &["in","on","at","by","for","from","with","without","during","through","throughout","behind","beneath","under","over","between","among","around","across","beside","besides","inside","outside","within","beyond","toward","towards","against","along","into","onto","upon","despite"];
