use serde_json::Value;
use std::{collections::VecDeque,time::{SystemTime,UNIX_EPOCH}};

const WINDOW:u64=120;
const COOLDOWN:u64=8*60;
const HOURLY:usize=3;
const DAILY:usize=12;
const CHANCE:u64=35;

pub const PROMPT:&str="You are considering joining a public group discussion without being mentioned. The current message is NOT addressed to you; the supplied recent messages are the only context. Do not assume the people know you, invent facts, infer anyone's private sexual interests, or make personal or sexual remarks about members. Only offer a brief, useful, non-graphic general comment or mild joke if it naturally fits. No unsolicited flirting, personal teasing or roasts. Do not provide explicit sexual content, target anyone with adult jokes, discuss personal sexual experiences, use external tools, or comment on sensitive situations. If unsure, the discussion is private or serious, the topic is ambiguous, the conversation does not need you, or you would only repeat what was said, output exactly [SKIP]. Otherwise output at most one short sentence, no links, no names, and no invented facts.";

#[derive(Clone,Copy,PartialEq,Eq,Debug)]
enum Topic { Explicit, Corn, None }
fn words(s:&str)->Vec<&str>{s.split(|c:char|!c.is_alphanumeric()).filter(|s|!s.is_empty()).collect()}
fn has(w:&[&str],terms:&[&str])->bool{w.iter().any(|x|terms.contains(x))}
fn classify(text:&str)->Topic{
    let lower=text.to_lowercase();
    let w=words(&lower);
    if has(&w,&["porn","pornography","porno","sex","sexual","nsfw","intercourse"]) ||
        lower.contains("సెక్స్") || lower.contains("పోర్న్") {return Topic::Explicit;}
    if w.contains(&"corn") && !has(&w,&["food","eat","eating","recipe","cooking","farm","popcorn","kernel","kernels","flour","sweet","maize","starch","cob","butter","boiled","roasted","crop","harvest","soup","salad"]) {return Topic::Corn;}
    Topic::None
}
fn sensitive(text:&str)->bool{
    let l=text.to_lowercase();let w=words(&l);
    has(&w,&["minor","minors","underage","child","children","kid","kids","teen","teens","teenager","teenagers","school","rape","raped","abuse","assault","victim","trauma","coercion","consent","pregnant","pregnancy","condom","contraception","std","sti","medical","health","pain","harassment","blackmail","leak","leaked","nudes","nude"]) ||
        ["sex education","sexual orientation","sexual health","years old","year old","my sex","my porn","your sex","your porn","i watched","send porn","porn link","porn video"].iter().any(|p|l.contains(*p))
}
fn quiet_request(text:&str,username:&str)->bool{
    let l=text.to_lowercase();
    (l.contains("sweety") || l.contains("momo") || l.contains(username.to_lowercase().as_str()) || l.contains("bot")) &&
        ["stop replying","stop talking","stop jumping in","stop joining","stay out","don't reply","do not reply","don't join","do not join","no bot","shut up","leave us alone","be quiet"].iter().any(|p|l.contains(*p))
}
fn open_conversation(msg:&Value,text:&str)->bool{
    if !msg["sender_chat"].is_null() || !msg["forward_origin"].is_null() ||
        !msg["via_bot"].is_null() || !msg["reply_to_message"].is_null() || text.contains('@') {return false;}
    !msg["entities"].as_array().map_or(false,|a|a.iter().any(|e|matches!(e["type"].as_str(),Some("mention"|"text_mention"|"bot_command"))))
}
pub fn now()->u64 {SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()}
pub fn sample(chat:i64,msg:i64)->u64{
    let mut x=(chat as u64).wrapping_add((msg as u64).wrapping_mul(0x9E3779B97F4A7C15));
    x=(x^(x>>30)).wrapping_mul(0xBF58476D1CE4E5B9);
    x=(x^(x>>27)).wrapping_mul(0x94D049BB133111EB);
    (x^(x>>31))%100
}
struct Signal {user:i64,thread:Option<i64>,at:u64,message:String,topic:Topic}
#[derive(Default)]
pub struct State{
    signals:VecDeque<Signal>,
    attempts:VecDeque<u64>,
    muted_until:u64,
}
impl State{
    pub fn consider(&mut self,msg:&Value,text:&str,thread:Option<i64>,addressed:bool,username:&str,now:u64,draw:u64)->Option<Vec<String>>{
        let sent=msg["date"].as_u64()?;
        if sent>now.saturating_add(10)||now.saturating_sub(sent)>WINDOW{return None;}
        let user=msg["from"]["id"].as_i64().filter(|id|*id>0)?;
        if quiet_request(text,username){
            self.muted_until=now.saturating_add(60*60);self.signals.clear();return None;
        }
        if sensitive(text){
            self.signals.retain(|s|s.thread!=thread);
            self.muted_until=self.muted_until.max(now.saturating_add(5*60));
            return None;
        }
        if !open_conversation(msg,text){return None;}
        self.signals.retain(|s|now.saturating_sub(s.at)<=WINDOW);
        self.attempts.retain(|t|now.saturating_sub(*t)<24*60*60);
        let topic=classify(text);
        if topic==Topic::None{return None;}
        let prior=self.signals.iter().filter(|s|s.thread==thread&&s.user!=user).collect::<Vec<_>>();
        let confirmed=prior.iter().any(|s|s.topic==Topic::Explicit);
        let context=prior.iter().rev().filter(|s|s.topic==Topic::Explicit).take(2).map(|s|s.message.clone()).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>();
        // Corn alone never starts a topic; it needs explicit context from another speaker.
        self.signals.push_back(Signal{user,thread,at:now,message:text.chars().take(300).collect(),topic});
        while self.signals.len()>12{self.signals.pop_front();}
        if addressed||!confirmed||now<self.muted_until||draw>=CHANCE{return None;}
        if self.attempts.back().map_or(false,|t|now.saturating_sub(*t)<COOLDOWN) ||
            self.attempts.len()>=DAILY ||
            self.attempts.iter().filter(|t|now.saturating_sub(**t)<3600).count()>=HOURLY{return None;}
        // Reserve the attempt before AI invocation, including skips and failures.
        self.attempts.push_back(now);
        Some(context)
    }
    pub fn clear_context(&mut self){self.signals.clear();}
}
pub fn usable(answer:&str)->bool{
    let t=answer.trim();let lower=t.to_lowercase();
    !t.is_empty() && t.chars().count()<=220 && !t.contains('\n') && !lower.contains("[skip]") &&
        !lower.contains("http://") && !lower.contains("https://") && !t.contains('@') && !sensitive(t) &&
        !has(&words(&lower),&["cock","dick","pussy","cum","cunt","fuck","fucked","fucking","blowjob","anal","penetration","masturbate","masturbation","orgasm","naked"])
}
#[cfg(test)]
mod tests{
    use super::*;
    use serde_json::json;
    fn msg(id:i64,date:u64)->Value{json!({"date":date,"from":{"id":id}})}
    #[test]fn exact_keywords_and_corn(){
        assert_eq!(classify("corn flour"),Topic::None);
        assert_eq!(classify("Sussex and pornography"),Topic::Explicit);
        assert_eq!(classify("Sussex"),Topic::None);
        let mut s=State::default();
        assert!(s.consider(&msg(1,1000),"corn",None,false,"momo",1000,0).is_none());
        assert!(s.consider(&msg(2,1001),"corn",None,false,"momo",1001,0).is_none());
        assert!(s.consider(&msg(3,1002),"porn",None,false,"momo",1002,0).is_none());
        assert!(s.consider(&msg(4,1003),"corn",None,false,"momo",1003,0).is_some());
    }
    #[test]fn requires_recent_other_speaker_and_same_thread(){
        let mut s=State::default();
        assert!(s.consider(&msg(1,1000),"porn",Some(5),false,"momo",1000,0).is_none());
        assert!(s.consider(&msg(1,1001),"sex",Some(5),false,"momo",1001,0).is_none());
        assert!(s.consider(&msg(2,1002),"sex",Some(6),false,"momo",1002,0).is_none());
        assert!(s.consider(&msg(2,1003),"sex",Some(5),false,"momo",1003,99).is_none());
        assert!(s.consider(&msg(3,1004),"sex",Some(5),false,"momo",1004,0).is_some());
        assert!(s.consider(&msg(4,1005),"porn",Some(5),false,"momo",1005,0).is_none());
        assert!(s.consider(&msg(4,1),"porn",Some(5),false,"momo",2000,0).is_none());
    }
    #[test]fn sensitive_and_opt_out(){
        let mut s=State::default();
        s.consider(&msg(1,1000),"porn",None,false,"momo",1000,99);
        assert!(s.consider(&msg(2,1001),"sex education for children",None,false,"momo",1001,0).is_none());
        assert!(s.consider(&msg(3,1002),"porn",None,false,"momo",1002,0).is_none());
        s.consider(&msg(1,1003),"Momo stop joining",None,true,"momo",1003,0);
        s.consider(&msg(1,1004),"porn",None,false,"momo",1004,0);
        assert!(s.consider(&msg(2,1005),"sex",None,false,"momo",1005,0).is_none());
        assert!(!usable("[SKIP]"));assert!(!usable("https://example.org"));assert!(usable("Fair point."));
    }
    #[test]fn hourly_and_daily_caps(){
        let mut h=State::default();
        h.attempts.extend([1000,1600,2200]);
        h.consider(&msg(1,2800),"porn",None,false,"momo",2800,99);
        assert!(h.consider(&msg(2,2801),"sex",None,false,"momo",2801,0).is_none());
        let mut d=State::default();
        d.attempts.extend((1..=12).map(|i|i*3600));
        d.consider(&msg(1,50000),"porn",None,false,"momo",50000,99);
        assert!(d.consider(&msg(2,50001),"sex",None,false,"momo",50001,0).is_none());
        assert!(!usable(&"a".repeat(221)));
        assert!(!usable("One\nTwo"));
    }
    #[test]fn reply_to_other_member_does_not_trigger(){
        let mut s=State::default();
        s.consider(&msg(1,1000),"porn",None,false,"momo",1000,0);
        let mut m=msg(2,1001);m["reply_to_message"]=json!({"from":{"id":1}});
        assert!(s.consider(&m,"sex",None,false,"momo",1001,0).is_none());
    }
}
