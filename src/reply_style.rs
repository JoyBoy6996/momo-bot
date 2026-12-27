//! Conservative language hints and a bounded conversational reply guard.
//! Unknown text is left to the model; these are not full language classifiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Language {
    en:bool, hi:bool, te:bool, other:bool,
}
fn words(s:&str)->Vec<&str>{
    s.split(|c:char|c.is_whitespace()||c.is_ascii_punctuation()||matches!(c,'…'|'“'|'”'|'‘'|'’'|'।'|'॥')).filter(|w|!w.is_empty()).collect()
}
pub fn clean(text:&str,username:&str)->String{
    let mention=format!("@{}",username);
    text.split_whitespace().filter(|w|!w.trim_matches(|c:char|matches!(c,','|'.'|'!'|'?'|':'|';'|'('|')')).eq_ignore_ascii_case(&mention)).collect::<Vec<_>>().join(" ")
}
pub fn detect(text:&str)->Language{
    let lower=text.to_lowercase();
    let w=words(&lower);
    let mut l=Language::default();
    l.en=w.iter().any(|v|matches!(*v,"hey"|"hello"|"hi"|"you"|"your"|"i"|"me"|"we"|"what"|"why"|"how"|"where"|"when"|"who"|"the"|"is"|"are"|"thanks"|"thank"|"sorry"|"fuck"|"fucking"|"shit"|"bullshit"|"bitch"|"dumbass"|"asshole"|"idiot"|"stupid"|"good"|"bad"|"nice"|"let"|"stop"|"please"|"roast"));
    l.hi=w.iter().any(|v|matches!(*v,"kya"|"kyun"|"kaise"|"nahi"|"nahin"|"hai"|"hain"|"teri"|"tera"|"tumhara"|"tum"|"bhai"|"zyada"|"seedhe"|"bakwas"|"bakwaas"|"bekaar"|"nikamma"|"achha"|"accha"|"matlab"|"karna"|"bolo"));
    l.te=w.iter().any(|v|matches!(*v,"enti"|"enduku"|"nuvvu"|"neeku"|"naku"|"naaku"|"ledu"|"avunu"|"cheppu"|"chesav"|"chey"|"kada"|"vedhava"|"vedava"|"chetta"|"sodi"|"pichi"|"rey"|"emiti"));
    for ch in text.chars(){
        match ch as u32 {
            0x0900..=0x097f=>l.hi=true,
            0x0c00..=0x0c7f=>l.te=true,
            _=>if ch.is_alphabetic()&&!matches!(ch as u32,0x0041..=0x024f|0x1e00..=0x1eff){l.other=true;},
        }
    }
    l
}
impl Language {
    pub fn hint(self)->&'static str{
        if self.other {return "Match the current message's language; other scripts may be present.";}
        match (self.en,self.hi,self.te){
            (true,false,false)=>"English only. Do not switch to Hindi or Telugu, including transliterated slang.",
            (false,true,false)=>"Hindi. Match the current message's script (Devanagari or Roman Hindi).",
            (false,false,true)=>"Telugu. Match the current message's script (Telugu or Roman Telugu).",
            (true,true,false)=>"English and Hindi mixed; use the same mix.",
            (true,false,true)=>"English and Telugu mixed; use the same mix.",
            (false,true,true)=>"Hindi and Telugu mixed; use the same mix.",
            (true,true,true)=>"Mixed English, Hindi and Telugu; use the same mix.",
            _=>"Match the language in the current message; do not infer it from the sender's name or old replies.",
        }
    }
    pub fn allows(self,language:&str)->bool{
        !self.other && match language{"english"=>self.en,"hindi"=>self.hi,"telugu"=>self.te,_=>false}
    }
    fn mismatch(self,answer:&str)->bool{
        if self.other||!(self.en||self.hi||self.te){return false;}
        let got=detect(answer);
        if got.other{return true;}
        // An emoji, name, link, or unrecognized short reply is not evidence
        // of switching. In a mixed-language message, any of its languages fits.
        if !(got.en||got.hi||got.te){return false;}
        (got.hi&&!self.hi)||(got.te&&!self.te)||(!self.en&&got.en&&!got.hi&&!got.te)
    }
}
pub fn vocabulary_language(word:&str)->&'static str{
    match word {
        "bakwas"|"bakwaas"|"bekaar"|"nikamma"|"बकवास"|"बेकार"=>"hindi",
        "vedhava"|"vedava"|"chetta"|"sodi"|"చెత్త"|"సోది"|"వెధవ"=>"telugu",
        _=>"english",
    }
}
fn normalized(s:&str)->String{words(&s.to_lowercase()).join(" ")}
fn language_request(s:&str)->bool{
    let l=s.to_lowercase();
    ["translate","translation","meaning of","how to say","in english","in hindi","in telugu","reply in","respond in","speak in","say in","write in"].iter().any(|p|l.contains(*p))
}
fn family_or_slur(s:&str)->bool{
    let l=normalized(s);
    let w=l.split_whitespace().collect::<Vec<_>>();
    w.iter().any(|v|matches!(*v,"nigga"|"nigger"|"madarchod"|"maderchod"|"motherchod"|"motherchodh"|"matherchod"|"matherchodh"|"behenchod"|"bhenchod"|"bhosda"|"bhosada"|"bhosdike"|"bhosdi"|"bhosdika"|"chut"|"choot"|"chuth"|"lanja"|"రండీ")) ||
        ["teri maa","tere maa","teri ma","maa ki","maa ka","your mother s","your sister s"].iter().any(|p|format!(" {} ",l).contains(&format!(" {} ",p)))
}
pub fn greeting_with_insult(text:&str)->bool{
    let l=normalized(text);
    let w=l.split_whitespace().collect::<Vec<_>>();
    w.len()==2&&matches!(w[0],"hey"|"hi"|"hello")&&matches!(w[1],"bitch"|"idiot"|"dumbass"|"asshole"|"stupid"|"moron")
}
pub fn validate(input:&str,expected:Language,answer:&str,recent:&[&str],banter:bool,no_roasts:bool)->Result<(),&'static str>{
    if answer.trim().is_empty(){return Err("empty reply");}
    let casual=input.chars().count()<=200&&!language_request(input);
    let got=detect(answer);
    let shares_language=(expected.en&&got.en)||(expected.hi&&got.hi)||(expected.te&&got.te);
    // A detailed answer can contain loanwords, quoted names or foreign terms.
    if !language_request(input)&&expected.mismatch(answer)&&(answer.split_whitespace().count()<=35||!shares_language){return Err("language mismatch");}
    // Do not censor factual discussion or requested translations simply because
    // a word appears. Casual generated attacks must not target family or race.
    if casual&&family_or_slur(answer){return Err("family insult or slur");}
    if casual&&((no_roasts&&crate::memory::is_banter(answer))||((no_roasts||!banter||greeting_with_insult(input))&&crate::memory::strong_attack(answer))){
        return Err("unwanted escalation");
    }
    if banter {
        let norm=normalized(answer);
        if norm.split_whitespace().count()>=3&&recent.iter().any(|a|normalized(a)==norm){return Err("repeated comeback");}
    }
    Ok(())
}
// Verified role restrictions are enforced in addition to the ordinary guard.
// This is conservative and heuristic; do not use stored scores as authority.
pub fn validate_role(input:&str,answer:&str,role:crate::group_role::Role)->Result<(),&'static str>{
    if !role.gentle_only()||language_request(input){return Ok(());}
    let lower=answer.to_lowercase();
    let strong=words(&lower).iter().any(|w|matches!(*w,"fuck"|"fucking"|"fucked"|"shit"|"bullshit"|"bitch"|"asshole"|"dumbass"|"jackass"|"bastard"|"cunt"|"stfu"|"motherfucker"|"madarchod"|"matherchodh"|"chutiya"|"behenchod"));
    if crate::memory::strong_attack(answer)||(input.chars().count()<=200&&strong){return Err("protected group role: excessive roast");}
    Ok(())
}
// For direct banter outside the rare-sharp gate, apply the gentle reply
// restrictions without changing actual Telegram authority or memory scores.
pub fn validate_soft_banter(input:&str,answer:&str,banter:bool,sharp_allowed:bool)->Result<(),&'static str>{
    if !banter||sharp_allowed{return Ok(());}
    validate_role(input,answer,crate::group_role::Role::Owner).map_err(|_|"sweetness-first banter: excessive roast")
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn matches_current_language(){
        let en=detect("Hey bitch");
        assert!(en.allows("english")&&!en.allows("hindi"));
        assert!(validate("Hey bitch",en,"Teri maa ka bhosda, seedhe baat kar.",&[],true,false).is_err());
        let en=detect("Fuck you nigga");
        assert!(validate("Fuck you nigga",en,"Teri maa ki chut, zyada uchal mat.",&[],true,false).is_err());
        assert!(validate("Fuck you",detect("Fuck you"),"Fuck off, try harder.",&[],true,false).is_ok());
        let mixed=detect("hey kya kar rahe ho");
        assert!(mixed.allows("english")&&mixed.allows("hindi"));
        assert!(detect("nuvvu enti").allows("telugu"));
        assert!(detect("ఏంటి").allows("telugu"));
        assert!(validate("Translate this in Hindi",detect("Translate this in Hindi"),"नमस्ते",&[],false,false).is_ok());
        assert!(validate("hello",detect("hello"),"Hey! What's up?",&[],false,false).is_ok());
    }
    #[test] fn gentle_banter_default(){
        assert!(validate_soft_banter("fuck you","Fuck off, try harder.",true,false).is_err());
        assert!(validate_soft_banter("fuck you","Someone is feeling grumpy.",true,false).is_ok());
        assert!(validate_soft_banter("fuck you","Fuck off, try harder.",true,true).is_ok());
        assert!(validate_soft_banter("What does fuck mean?","It is strong profanity.",false,false).is_ok());
    }
    #[test] fn role_guard_keeps_admin_roasts_but_protects_owner(){
        use crate::group_role::Role;
        for role in [Role::Owner,Role::AnonymousAdmin,Role::Unknown]{
            assert!(validate_role("fuck you","Fuck off, try harder.",role).is_err());
            assert!(validate_role("fuck you","Nice try.",role).is_ok());
        }
        assert!(validate_role("fuck you","Fuck off, try harder.",Role::Admin).is_ok());
        assert!(validate_role("fuck you","Fuck off, try harder.",Role::Member).is_ok());
    }
    #[test] fn escalation_and_repetition(){
        let en=detect("Hey bitch");
        assert!(validate("Hey bitch",en,"Fuck you.",&[],true,false).is_err());
        assert!(validate("hey",detect("hey"),"Fuck you.",&[],false,false).is_err());
        assert!(validate("fuck you",detect("fuck you"),"Fuck off, try harder.",&["fuck off try harder"],true,false).is_err());
        assert!(validate("fuck you",detect("fuck you"),"Fuck off.",&[],true,true).is_err());
        assert!(validate("fuck you",detect("fuck you"),"That was weak.",&[],true,false).is_ok());
    }
}
