//! Conservative automatic support for the verified group owner.
//! No authority, scoring changes or raw-chat persistence.
use crate::group_role::OwnerInfo;
use serde_json::Value;
use std::collections::VecDeque;
const WINDOW:u64=3600;
const COOLDOWN:u64=60;
const RECENT_REPLY:u64=120;
const MAX_ATTEMPTS:usize=5;
const MAX_REPLIES:usize=96;
pub const PROMPT:&str="OWNER DEFENSE: This is an unsolicited reply to a narrowly verified direct insult aimed at the group owner. You have only the current attack text, not the whole dispute. If it could be criticism, political disagreement, a joke between others, a sensitive topic, or already-handled conflict, output exactly [SKIP]. Otherwise give one short witty, non-graphic comeback about the insulting behavior or weak comeback, not about the person's traits. Be supportive of the owner's right to respectful treatment, not automatically their opinions or claims. Do not threaten, pile on, escalate, repeat slurs, use family insults, flirt, reveal profiles, invent facts, give commands, or start a political argument. No names, links or mentions. Keep it mild enough for an unsolicited reply and output only the line.";
const INSULTS:&[&str]=&["idiot","dumb","stupid","moron","dumbass","asshole","clown","useless","bitch","bastard","madarchod","maderchod","motherchod","motherchodh","matherchodh","matherchod","behenchod","bhenchod","chutiya","chutia","chutiye","vedhava","vedava","వెధవ","बेवकूफ","nikamma"];
fn tokens(s:&str)->Vec<&str>{
    s.split(|c:char|c.is_whitespace()||c.is_ascii_punctuation()||matches!(c,'…'|'“'|'”'|'‘'|'’'|'।'|'॥')).filter(|w|!w.is_empty()).collect()
}
fn plain_message(msg:&Value,text:&str,at:u64)->bool{
    if text.trim().is_empty()||text.chars().count()>160||text.contains('\n')||text.contains('?')||text.contains('？')||text.contains('"')||text.contains('“')||text.contains('”')||text.contains(char::from(96))||text.starts_with('/') {return false;}
    if msg["from"]["is_bot"]==true||!msg["sender_chat"].is_null()||!msg["forward_origin"].is_null()||!msg["via_bot"].is_null()||!msg["external_reply"].is_null()||!msg["quote"].is_null(){return false;}
    let Some(sent)=msg["date"].as_u64() else{return false;};
    if sent>at.saturating_add(10)||at.saturating_sub(sent)>RECENT_REPLY{return false;}
    !msg["entities"].as_array().map_or(false,|a|a.iter().any(|e|!matches!(e["type"].as_str(),Some("mention"|"text_mention"|"bold"|"italic"|"underline"|"strikethrough"))))
}
// Cheap prefilter avoids calling Telegram for ordinary messages.
pub fn potential(msg:&Value,text:&str,at:u64)->bool{
    if !plain_message(msg,text,at){return false;}
    let directed=!msg["reply_to_message"].is_null()||msg["entities"].as_array().map_or(false,|a|a.iter().any(|e|matches!(e["type"].as_str(),Some("mention"|"text_mention"))));
    let lower=text.to_lowercase();
    directed&&tokens(&lower).iter().any(|w|INSULTS.contains(w)||matches!(*w,"fuck"|"screw"|"stfu"))
}
fn remove_mentions(msg:&Value,text:&str,owner:&OwnerInfo)->Option<(String,bool)>{
    let units=text.encode_utf16().collect::<Vec<_>>();
    let mut spans=Vec::new();
    if let Some(entities)=msg["entities"].as_array(){
        for e in entities{
            let ty=e["type"].as_str()?;
            if !matches!(ty,"mention"|"text_mention"){continue;}
            let start=usize::try_from(e["offset"].as_u64()?).ok()?;
            let len=usize::try_from(e["length"].as_u64()?).ok()?;
            if len==0{return None;}
            let end=start.checked_add(len)?;
            let piece=String::from_utf16(units.get(start..end)?).ok()?;
            let owner_match=if ty=="text_mention"{e["user"]["id"].as_i64()==Some(owner.id)}
                else{owner.username.as_ref().map_or(false,|name|piece.eq_ignore_ascii_case(&format!("@{}",name)))};
            if !owner_match{return None;}
            spans.push((start,end));
        }
    }
    spans.sort_unstable();
    let mut cursor=0;let mut cleaned=Vec::new();
    for &(start,end) in &spans {
        if start<cursor{return None;}
        cleaned.extend_from_slice(units.get(cursor..start)?);cleaned.push(32);cursor=end;
    }
    cleaned.extend_from_slice(units.get(cursor..)?);
    let clean=String::from_utf16(&cleaned).ok()?;
    if clean.contains('@'){return None;}
    Some((clean,!spans.is_empty()))
}
fn clear_attack(text:&str,mentioned:bool)->bool{
    let lower=text.to_lowercase();
    let w=tokens(&lower);
    // Intentional narrow grammar: no arbitrary trailing clauses, debate or
    // quoted explanations, including criticism with incidental swear words.
    if w.as_slice()==["stfu"]||w.as_slice()==["fuck","you"]||w.as_slice()==["fuck","off"]||w.as_slice()==["screw","you"]||(mentioned&&w.as_slice()==["fuck"]){return true;}
    if w.starts_with(&["fuck","you"])&&w.len()==3&&INSULTS.contains(&w[2]){return true;}
    let target=if w.starts_with(&["you","are"])||w.starts_with(&["you","re"]){&w[2..]}
        else if w.starts_with(&["you"])||(mentioned&&w.starts_with(&["is"])){&w[1..]}else{&w[..]};
    let target=if target.first()==Some(&"a")||target.first()==Some(&"an"){&target[1..]}else{target};
    let target=if target.len()==2&&matches!(target[0],"fucking"|"damn"|"bloody"){&target[1..]}else{target};
    target.len()==1&&INSULTS.contains(&target[0])
}
pub fn attack(msg:&Value,text:&str,owner:&OwnerInfo,at:u64)->Option<String>{
    if !potential(msg,text,at){return None;}
    let user=msg["from"]["id"].as_i64().filter(|id|*id>0)?;
    if user==owner.id{return None;}
    let (clean,mentioned)=remove_mentions(msg,text,owner)?;
    let reply=&msg["reply_to_message"];
    let reply_owner=!reply.is_null()&&reply["from"]["id"].as_i64()==Some(owner.id)&&reply["sender_chat"].is_null();
    if !reply.is_null()&&!reply_owner{return None;}
    if !(reply_owner||mentioned)||!clear_attack(&clean,mentioned){return None;}
    Some(clean.trim().to_owned())
}
pub fn control(text:&str)->Option<bool>{
    let lower=text.trim().to_lowercase();
    let normalized=tokens(&lower).join(" ");
    match normalized.as_str(){
        "stop defending me"|"don t defend me"|"do not defend me"|"sweety stop defending me"|"sweety stop defending"|"stop owner defense"=>Some(false),
        "resume defending me"|"sweety resume defending me"|"enable owner defense"=>Some(true),
        _=>None
    }
}
#[derive(Default)]
pub struct State{
    paused:bool,
    attempts:VecDeque<u64>,
    last_id:i64,
    replies:VecDeque<(i64,i64,Option<i64>,u64)>,
    sent:VecDeque<String>,
}
impl State{
    pub fn paused(&self)->bool{self.paused}
    pub fn repeated(&self,text:&str)->bool{let normalized=tokens(&text.to_lowercase()).join(" ");self.sent.contains(&normalized)}
    pub fn record(&mut self,text:&str){self.sent.push_back(tokens(&text.to_lowercase()).join(" "));while self.sent.len()>10{self.sent.pop_front();}}
    pub fn set_enabled(&mut self,enabled:bool){self.paused=!enabled;}
    pub fn observe_reply(&mut self,msg:&Value,thread:Option<i64>,at:u64){
        if !msg["sender_chat"].is_null()||!msg["forward_origin"].is_null()||!msg["via_bot"].is_null()||msg["from"]["is_bot"]==true{return;}
        let Some(date)=msg["date"].as_u64() else{return;};
        if at.saturating_sub(date)>RECENT_REPLY||date>at.saturating_add(10){return;}
        if !msg["reply_to_message"]["sender_chat"].is_null(){return;}
        let (Some(from),Some(to))=(msg["from"]["id"].as_i64(),msg["reply_to_message"]["from"]["id"].as_i64())else{return;};
        if from<=0||to<=0{return;}
        self.replies.retain(|(_,_,_,t)|at.saturating_sub(*t)<=RECENT_REPLY);
        self.replies.push_back((from,to,thread,at));
        while self.replies.len()>MAX_REPLIES{self.replies.pop_front();}
    }
    pub fn reserve(&mut self,owner:i64,attacker:i64,thread:Option<i64>,id:i64,at:u64)->bool{
        if self.paused||id<=self.last_id{return false;}
        if self.replies.iter().any(|(from,to,topic,t)|*from==owner&&*to==attacker&&*topic==thread&&at.saturating_sub(*t)<=RECENT_REPLY){return false;}
        self.attempts.retain(|t|at.saturating_sub(*t)<WINDOW);
        if self.attempts.len()>=MAX_ATTEMPTS||self.attempts.back().map_or(false,|t|at.saturating_sub(*t)<COOLDOWN){return false;}
        self.attempts.push_back(at);self.last_id=id;true
    }
}
pub fn usable(answer:&str)->bool{
    let t=answer.trim();let l=t.to_lowercase();
    !t.is_empty()&&t.chars().count()<=180&&!t.contains('\n')&&!t.contains('@')&&!l.contains("[skip]")&&!l.contains("http")&&
    !["kill yourself","go die","i'll kill","i will kill","death to","beat you up","hurt you","go fuck yourself"].iter().any(|p|l.contains(*p))
}
#[cfg(test)]
mod tests{
    use super::*;use serde_json::json;
    fn owner()->OwnerInfo{OwnerInfo{id:7,username:Some("ownername".into())}}
    fn reply(id:i64,from:i64,to:i64,date:u64)->Value{json!({"message_id":id,"date":date,"from":{"id":from},"reply_to_message":{"from":{"id":to}}})}
    #[test]fn verified_target_only(){
        let o=owner();let msg=reply(10,9,7,1000);
        assert!(attack(&msg,"fuck you",&o,1000).is_some());
        assert!(attack(&msg,"you are stupid",&o,1000).is_some());
        for text in ["I disagree with your policy","you are stupid for voting BJP","fuck you for supporting Modi","what does fuck you mean?","he said fuck you","roast me","fuck this phone"]{assert!(attack(&msg,text,&o,1000).is_none(),"{}",text);}
        assert!(attack(&reply(10,9,8,1000),"fuck you",&o,1000).is_none());
        assert!(attack(&reply(10,7,7,1000),"fuck you",&o,1000).is_none());
        let mention=json!({"date":1000,"from":{"id":9},"entities":[{"type":"mention","offset":0,"length":10}]});
        assert!(attack(&mention,"@ownername idiot",&o,1000).is_some());
        assert!(attack(&mention,"@othername idiot",&o,1000).is_none());
        let tagged=json!({"date":1000,"from":{"id":9},"entities":[{"type":"text_mention","offset":0,"length":5,"user":{"id":7}}]});
        assert!(attack(&tagged,"Owner idiot",&o,1000).is_some());
        let mut forwarded=msg.clone();forwarded["forward_origin"]=json!({"type":"user"});
        assert!(attack(&forwarded,"fuck you",&o,1000).is_none());
        assert!(attack(&msg,"fuck you",&o,1201).is_none());
    }
    #[test]fn limits_owner_handling_and_pause(){
        let mut s=State::default();assert!(s.reserve(7,9,None,1,1000));assert!(!s.reserve(7,9,None,1,1061));
        assert!(!s.reserve(7,9,None,2,1020));
        for i in 2..=5{assert!(s.reserve(7,9,None,i,1000+(i as u64-1)*61));}
        assert!(!s.reserve(7,9,None,6,1400));assert!(s.reserve(7,9,None,7,4601));
        s.observe_reply(&reply(8,7,9,4700),Some(4),4700);
        assert!(!s.reserve(7,9,Some(4),9,4701));
        assert!(s.reserve(7,9,Some(5),9,4701));
        s.set_enabled(false);assert!(!s.reserve(7,9,None,10,4800));
        s.set_enabled(true);assert!(s.reserve(7,9,None,10,4800));
        assert_eq!(control("Sweety stop defending me"),Some(false));
        assert!(!usable("go die"));assert!(usable("That comeback needs work."));
    }
}
