//! Bounded, local observation of public group interaction patterns.
//! Never stores message text or guesses private traits.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const WEEK: u64 = 7 * 86400;
const COOLDOWN: u64 = 60;
const LIMIT: usize = 3;
const TOPICS: [&str; 10] = ["gaming","programming","phones","technology","movies","anime","sports","music","food","travel"];
const WORDS: [&[&str]; 10] = [
    &["game","games","gaming","bgmi","pubg","minecraft","valorant","fps","freefire"],
    &["code","coding","python","rust","javascript","programming","github","compiler"],
    &["phone","phones","android","iqoo","vivo","iphone","battery","screen"],
    &["computer","laptop","gpu","cpu","hardware","software","linux","windows"],
    &["movie","movies","cinema","film","films"], &["anime","manga"],
    &["cricket","football","sports","ipl","tennis","basketball"],
    &["music","song","songs","guitar","piano"], &["food","cooking","recipe","biryani"],
    &["travel","trip","vacation","tour","flight"],
];

fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

fn clean_message(msg: &Value) -> bool {
    ["forward_origin","forward_date","via_bot","quote","external_reply","sender_chat"].iter().all(|k| msg[*k].is_null())
        && !msg["entities"].as_array().map_or(false, |entities| entities.iter().any(|e| matches!(e["type"].as_str(), Some("code"|"pre"|"blockquote"|"expandable_blockquote"|"url"|"text_link"|"bot_command"))))
}

pub fn eligible(msg: &Value, text: &str, at: u64) -> bool {
    if !clean_message(msg) || msg["from"]["is_bot"] != false || msg["message_id"].as_i64().unwrap_or(0)<=0 || text.is_empty() || text.len()>1500 || text.starts_with('/') || text.contains("http") || text.contains('`') {return false;}
    let Some(sent) = msg["date"].as_u64() else {return false;};
    if sent>at.saturating_add(10) || at.saturating_sub(sent)>600 {return false;}
    let words=tokens(text);
    !words.iter().any(|w| matches!(w.as_str(),"porn"|"porno"|"corn"|"sex"|"sexual"|"nsfw"|"nude"|"nudes"|"masturbation"|"addict"|"addiction"|"diagnosis"|"depression"|"suicide"|"religion"|"caste"|"politics"|"bjp"|"modi"|"congress"))
}

fn human_id(user: &Value, bot_id: i64) -> Option<i64> {
    user["id"].as_i64().filter(|id| *id>0 && *id!=bot_id && user["is_bot"]==false)
}

// Only a Telegram-verified reply or text mention counts. Plain @names are not
// durable IDs and may have changed. Conflicting targets are ambiguous.
pub fn target_user(msg: &Value, bot_id: i64) -> Option<i64> {
    if !clean_message(msg) {return None;}
    let mut ids=Vec::new();
    if !msg["reply_to_message"].is_null() {
        let reply=&msg["reply_to_message"];
        if !reply["sender_chat"].is_null() {return None;}
        ids.push(human_id(&reply["from"],bot_id)?);
    }
    if let Some(entities)=msg["entities"].as_array() {
        for e in entities {
            if e["type"]=="text_mention" {
                if let Some(id)=human_id(&e["user"],bot_id) {if !ids.contains(&id){ids.push(id);}}
            }
        }
    }
    if ids.len()==1 {Some(ids[0])} else {None}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Summary {
    pub common_topics: Vec<String>,
    conversation_style: String,
    recent_activity: String,
    topic_counts: [u16; 10],
    recent: u16,
    questions: u16,
    playful: u16,
    pub messages_analyzed: u32,
    pub last_observed_at: u64,
    last_decay: u64,
    last_message_id: i64,
}

impl Summary {
    fn refresh(&mut self, at: u64) {
        if self.last_decay==0 {self.last_decay=at;return;}
        let weeks=at.saturating_sub(self.last_decay)/WEEK;
        if weeks==0 {return;}
        let shift=weeks.min(15) as u32;
        for count in &mut self.topic_counts {*count >>= shift;}
        self.recent >>= shift;
        self.questions >>= shift;
        self.playful >>= shift;
        self.last_decay=self.last_decay.saturating_add(weeks*WEEK);
        self.update_topics();
    }
    pub fn observe(&mut self, msg: &Value, text: &str, at: u64) -> bool {
        let id=msg["message_id"].as_i64().unwrap_or(0);
        if id<=self.last_message_id || !eligible(msg,text,at) {return false;}
        self.refresh(at);
        self.last_message_id=id;
        self.last_observed_at=at;
        self.messages_analyzed=self.messages_analyzed.saturating_add(1);
        self.recent=self.recent.saturating_add(1).min(1000);
        let words=tokens(text);
        for (count, labels) in self.topic_counts.iter_mut().zip(WORDS) {
            if words.iter().any(|w| labels.contains(&w.as_str())) {*count=count.saturating_add(1).min(1000);}
        }
        if text.contains('?') {self.questions=self.questions.saturating_add(1).min(1000);}
        if words.iter().any(|w|matches!(w.as_str(),"lol"|"lmao"|"haha"|"loll")) || text.contains('😂') || text.contains('🤣') {
            self.playful=self.playful.saturating_add(1).min(1000);
        }
        self.update_topics();
        true
    }
    fn update_topics(&mut self) {
        let mut topics:Vec<_>=self.topic_counts.iter().enumerate().filter(|(_,c)|**c>=3).collect();
        topics.sort_by_key(|(i,c)|(std::cmp::Reverse(**c),*i));
        self.common_topics=topics.into_iter().take(3).map(|(i,_)|TOPICS[i].to_owned()).collect();
        self.conversation_style=if self.playful>=3 && self.playful>self.questions {"often jokes"}else if self.questions>=3 {"often asks questions"}else{"mixed"}.to_owned();
        self.recent_activity=if self.recent>=50{"high"}else if self.recent>=10{"medium"}else{"low"}.to_owned();
    }
    pub fn prune(&mut self,at:u64){self.refresh(at);}
    pub fn valid(&self, at: u64) -> bool {
        self.last_observed_at<=at && self.last_decay<=at && self.last_message_id>=0 && self.recent<=1000 && self.questions<=self.recent && self.playful<=self.recent
            && self.topic_counts.iter().all(|c|*c<=self.recent) && {let mut copy=self.clone();copy.update_topics();copy.common_topics==self.common_topics && copy.conversation_style==self.conversation_style && copy.recent_activity==self.recent_activity}
    }
    pub fn view(&self, at: u64) -> Value {
        let mut s=self.clone();s.refresh(at);
        json!({"common_topics":s.common_topics,"conversation_style":s.conversation_style,"recent_activity":s.recent_activity,"messages_analyzed":s.messages_analyzed})
    }
}

// A single clearly directed exchange is not a relationship. Use only a small
// fixed lexicon, repeated signals, and no inferred motives/feelings.
// Strip only verified text-mention spans (Telegram uses UTF-16 offsets).
// Keep ordinary @handles in the classifier, so they cannot misattribute a signal.
pub fn directed_signal(msg:&Value,text:&str,peer:i64)->Option<i16> {
    let mut spans=Vec::new();
    if let Some(entities)=msg["entities"].as_array(){
        for e in entities {
            if e["type"]=="text_mention" && e["user"]["id"].as_i64()==Some(peer) {
                let start=usize::try_from(e["offset"].as_u64()?).ok()?;
                let len=usize::try_from(e["length"].as_u64()?).ok()?;
                if len==0{return None;}
                spans.push((start,start.checked_add(len)?));
            }
        }
    }
    if spans.is_empty(){return signal(text);}
    let mut raw:Vec<u16>=msg["text"].as_str()?.encode_utf16().collect();
    if raw.len()>1500{return None;}
    spans.sort_unstable();
    let mut previous=0;
    for &(start,end) in &spans {
        if start<previous||end>raw.len()||String::from_utf16(&raw[start..end]).is_err(){return None;}
        previous=end;
    }
    for (start,end) in spans.into_iter().rev(){raw.splice(start..end,[32u16]);}
    signal(&String::from_utf16(&raw).ok()?)
}

pub fn signal(text: &str) -> Option<i16> {
    let words=tokens(text);
    if words.iter().any(|w|matches!(w.as_str(),"lol"|"lmao"|"haha"|"joke"|"jk"|"jkng")) || text.contains('😂') || text.contains('🤣') || text.contains('?') || text.contains('"') || text.contains('“') {return None;}
    let normalized=words.join(" ");
    match normalized.as_str() {
        "thanks"|"thank you"|"thanks bro"|"nice work"|"well done"|"good job"|"you are awesome"|"great job" => Some(20),
        "fuck you"|"fuck off"|"you are stupid"|"you are an idiot"|"you idiot"|"shut up" => Some(-20),
        _=>None,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Edge {user_id:i64, interaction_score:i16, observations:u16, updated_at:u64}
impl Edge {
    fn effective(&self, at:u64)->i16 {
        let decay=(at.saturating_sub(self.updated_at)/WEEK).min(5) as i16*20;
        self.interaction_score.signum()*(self.interaction_score.abs()-decay).max(0)
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Relationships {positive:Vec<Edge>,negative:Vec<Edge>}
impl Relationships {
    pub fn is_empty(&self)->bool {self.positive.is_empty()&&self.negative.is_empty()}
    pub fn prune(&mut self,at:u64) {
        for list in [&mut self.positive,&mut self.negative] {
            list.retain(|e|e.effective(at)!=0);
            list.sort_by_key(|e|(std::cmp::Reverse(e.effective(at).abs()),std::cmp::Reverse(e.updated_at),e.user_id));
            list.truncate(LIMIT);
        }
    }
    pub fn record(&mut self,peer:i64,signal:i16,at:u64) {
        if peer<=0 || !matches!(signal,-20|20) {return;}
        self.prune(at);
        let former=self.positive.iter().chain(&self.negative).find(|e|e.user_id==peer).cloned();
        if former.as_ref().map_or(false,|e|at.saturating_sub(e.updated_at)<COOLDOWN){return;}
        self.positive.retain(|e|e.user_id!=peer);
        self.negative.retain(|e|e.user_id!=peer);
        let score=(former.as_ref().map_or(0,|e|e.effective(at))+signal).clamp(-100,100);
        if score==0{return;}
        let observations=former.as_ref().filter(|e|e.interaction_score.signum()==score.signum()).map_or(1,|e|e.observations.saturating_add(1).min(1000));
        let edge=Edge{user_id:peer,interaction_score:score,observations,updated_at:at};
        if score>0{self.positive.push(edge);}else{self.negative.push(edge);}
        self.prune(at);
    }
    pub fn pattern(&self,peer:i64,at:u64)->Option<&'static str> {
        let edge=self.positive.iter().chain(&self.negative).find(|e|e.user_id==peer)?;
        if edge.observations<3{return None;}
        match edge.effective(at) {60..=100=>Some("repeated friendly exchanges"),-100..=-60=>Some("repeated tense exchanges"),_=>None}
    }
    pub fn valid(&self,owner:i64,at:u64,known:impl Fn(i64)->bool)->bool{
        if self.positive.len()>LIMIT || self.negative.len()>LIMIT {return false;}
        let mut seen=Vec::new();
        for (list,sign) in [(&self.positive,1),(&self.negative,-1)]{
            for e in list{
                if e.user_id<=0||e.user_id==owner||!known(e.user_id)||seen.contains(&e.user_id)||e.updated_at>at||e.interaction_score.signum()!=sign||!(-100..=100).contains(&e.interaction_score)||!(1..=1000).contains(&e.observations){return false;}
                seen.push(e.user_id);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn msg(id:i64,at:u64)->Value {json!({"message_id":id,"date":at,"from":{"id":7,"is_bot":false},"reply_to_message":{"from":{"id":8,"is_bot":false}}})}
    #[test] fn summary_is_bounded_deduplicated_and_decays(){
        let mut s=Summary::default();
        for i in 1..=3 {assert!(s.observe(&msg(i,100),"BGMI game",100));}
        assert!(!s.observe(&msg(3,100),"BGMI game",100));
        assert!(!s.observe(&msg(4,100),"porn addiction",100));
        assert_eq!(s.view(100)["common_topics"],json!(["gaming"]));
        assert_eq!(s.view(100+WEEK)["common_topics"],json!([]));
        assert!(s.valid(100));
    }
    #[test] fn verified_targets_and_ambiguity(){
        let mut m=msg(1,100);
        assert_eq!(target_user(&m,42),Some(8));
        assert_eq!(target_user(&m,8),None);
        m["entities"]=json!([{"type":"text_mention","user":{"id":9,"is_bot":false}}]);
        assert_eq!(target_user(&m,42),None);
        m["reply_to_message"]=Value::Null;
        assert_eq!(target_user(&m,42),Some(9));
        m["text"]=json!("😀 thanks Alex");
        m["entities"]=json!([{"type":"text_mention","offset":10,"length":4,"user":{"id":9,"is_bot":false}}]);
        assert_eq!(directed_signal(&m,"😀 thanks Alex",9),Some(20));
        m["forward_origin"]=json!({});
        assert_eq!(target_user(&m,42),None);
    }
    #[test] fn relationships_cap_cooldown_threshold_decay_and_reversal(){
        let mut r=Relationships::default();
        r.record(8,20,100);r.record(8,20,101);
        assert_eq!(r.pattern(8,101),None);
        r.record(8,20,160);r.record(8,20,220);
        assert_eq!(r.pattern(8,220),Some("repeated friendly exchanges"));
        r.record(8,-20,280);
        assert_eq!(r.pattern(8,280),None);
        for peer in 10..20 {r.record(peer,20,300);r.record(peer,-20,360);}
        for peer in 20..30 {r.record(peer,-20,400);}
        assert!(r.positive.len()<=3&&r.negative.len()<=3);
        assert!(r.valid(7,400,|_|true));
        r.prune(400+5*WEEK);
        assert!(r.is_empty());
        assert_eq!(signal("fuck you lol"),None);
        assert_eq!(signal("thanks"),Some(20));
    }
}
