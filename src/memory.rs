use anyhow::{anyhow, bail, Context, Result};
use reqwest::{Client, multipart};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::{SystemTime, UNIX_EPOCH, Duration}};
use tokio::sync::Mutex;

const PERIOD: u64 = 6 * 60 * 60;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const ARCHIVE_VERSION: u32 = 4;
const MAX_PATTERN_MEMBERS: usize = 2048;
const BASE_SCORE: u8 = 3;
const SCORE_COOLDOWN: u64 = 60;
const REPEAT_WINDOW: u64 = 300;
const DECAY_INTERVAL: u64 = 86400;
const MAX_PROFANITY: usize = 30;
const MAX_GROUPS: usize = 128;
const MAX_MEMBERS: usize = 128;
const MAX_OLD: usize = 8;
const MAX_PERSONALITY_NOTES: usize = 32;
const MAX_PERSONALITY_NOTE: usize = 500;
const MAX_PERSONALITY_TOTAL: usize = 6000;
const FILE: &str = "momo_memory.json";
// Learn only previously recognized general profanity, not arbitrary messages.
const PROFANITY: &[&str]= &["fuck","fucking","shit","bullshit","damn","goddamn","crap","asshole","dumbass","jackass","bastard","piss","pissed","screw","wtf","stfu","bloody","bugger","hell","bakwas","bakwaas","bekaar","nikamma","vedhava","vedava","chetta","sodi","बकवास","बेकार","చెత్త","సోది","వెధవ"];
const INSULTS: &[&str]= &["idiot","stupid","dumb","moron","useless","clown","asshole","dumbass","jackass","bastard","madarchod","maderchod","motherchod","motherchodh","matherchodh","matherchod","behenchod","bhenchod","chutiya","chutia","chutiye","vedhava","vedava","nikamma","వెధవ","बेवकूफ"];
const VIBES: &[&str] = &["casual","chaotic","gaming","tech","research","mixed","serious"];

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }
fn clip(s: &str, n: usize) -> String { s.chars().take(n).collect() }
fn caption(bot_id: i64) -> String { format!("Momo memory backup v1 (bot {})",bot_id) }
// Admin-curated group catchphrases, not quotes/transcripts or member profiles.
fn valid_joke(s:&str)->bool {
    !s.trim().is_empty() && s.chars().count()<=80 &&
    s.chars().all(|c|c.is_alphabetic() || c==' ' || matches!(c,'!'|'?'|','|'.'|'\''|'-')) &&
    !s.to_lowercase().contains("http") && !s.contains("..")
}

// Keep one bounded vocabulary internally; serialize it in language buckets.
// Versions 1/2 contained no vocabulary or a flat list, respectively.
fn serialize_vocabulary<S:serde::Serializer>(words:&Vec<String>,serializer:S)->std::result::Result<S::Ok,S::Error>{
    let mut buckets:BTreeMap<&str,Vec<&str>>=BTreeMap::new();
    for word in words {buckets.entry(crate::reply_style::vocabulary_language(word)).or_default().push(word);}
    buckets.serialize(serializer)
}
fn deserialize_vocabulary<'de,D:serde::Deserializer<'de>>(deserializer:D)->std::result::Result<Vec<String>,D::Error>{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Wire {Flat(Vec<String>),Buckets(BTreeMap<String,Vec<String>>)}
    match Wire::deserialize(deserializer)?{
        Wire::Flat(words)=>Ok(words),
        Wire::Buckets(buckets)=>{
            let mut words=Vec::new();
            for (lang,items) in buckets{
                if !matches!(lang.as_str(),"english"|"hindi"|"telugu")||items.iter().any(|w|crate::reply_style::vocabulary_language(w)!=lang.as_str()){
                    return Err(serde::de::Error::custom("Invalid profanity language bucket"));
                }
                words.extend(items);
            }
            Ok(words)
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(from="MemberWire")]
struct Member {
    name:String,
    score:u8,
    last_score_update:u64,
    last_interaction:u64,
    last_provocation:u64,
    last_message_id:i64,
    no_roasts:bool,
    #[serde(serialize_with="serialize_vocabulary")]
    learned_profanity:Vec<String>,
    #[serde(skip_serializing_if="Option::is_none")]
    summary:Option<crate::member_patterns::Summary>,
    #[serde(skip_serializing_if="crate::member_patterns::Relationships::is_empty")]
    relationships:crate::member_patterns::Relationships,
}
impl Default for Member {
    fn default()->Self {Self{name:String::new(),score:BASE_SCORE,last_score_update:0,last_interaction:0,last_provocation:0,last_message_id:0,no_roasts:false,learned_profanity:Vec::new(),summary:None,relationships:Default::default()}}
}
// Read legacy fields but do not write them back.
#[derive(Deserialize,Default)]
#[serde(default,deny_unknown_fields)]
struct MemberWire {
    #[serde(alias="nickname")] name:String,
    score:Option<u8>,
    last_score_update:u64,
    last_interaction:u64,
    last_provocation:u64,
    last_message_id:i64,
    no_roasts:bool,
    #[serde(deserialize_with="deserialize_vocabulary")]
    learned_profanity:Vec<String>,
    summary:Option<crate::member_patterns::Summary>,
    relationships:crate::member_patterns::Relationships,
    #[serde(rename="username")] _username:String,
    #[serde(rename="language")] _language:String,
    humour:String,
    #[serde(rename="interests")] _interests:Vec<String>,
}
impl From<MemberWire> for Member {
    fn from(w:MemberWire)->Self {
        Self{name:w.name,score:w.score.unwrap_or(BASE_SCORE),last_score_update:w.last_score_update,last_interaction:w.last_interaction,last_provocation:w.last_provocation,last_message_id:w.last_message_id,no_roasts:w.no_roasts||w.humour=="no roasts",learned_profanity:w.learned_profanity,summary:w.summary,relationships:w.relationships}
    }
}
impl Member {
    fn valid(&self,at:u64)->bool {
        self.name.chars().count()<=80 && (1..=10).contains(&self.score) && self.last_message_id>=0 &&
        self.last_score_update<=at && self.last_interaction<=at && self.last_provocation<=at &&
        self.learned_profanity.len()<=MAX_PROFANITY && self.learned_profanity.iter().enumerate().all(|(i,w)|PROFANITY.contains(&w.as_str())&&!self.learned_profanity[..i].contains(w))
    }
    fn decay(&mut self,at:u64) {
        if self.last_interaction>0&&self.score>BASE_SCORE {
            let days=at.saturating_sub(self.last_interaction)/DECAY_INTERVAL;
            self.score=self.score.saturating_sub(days.min(10) as u8).max(BASE_SCORE);
        }
    }
    fn learn(&mut self,words:&[&str]) {
        for word in words {
            if !PROFANITY.contains(word)||self.learned_profanity.iter().any(|w|w.as_str()==*word){continue;}
            if self.learned_profanity.len()==MAX_PROFANITY{self.learned_profanity.remove(0);}
            self.learned_profanity.push((*word).to_owned());
        }
    }
}
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Group {
    name: String,
    personality: String,
    #[serde(default)]
    inside_jokes: Vec<String>,
    members: BTreeMap<i64, Member>,
}
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Personality {
    #[serde(default)]
    base_prompt: String,
    #[serde(default)]
    additions: Vec<String>,
}
impl Personality {
    fn valid(&self)->bool{
        self.base_prompt.chars().count()<=16000 && self.additions.len()<=MAX_PERSONALITY_NOTES &&
            self.additions.iter().all(|s|valid_personality_note(s)) &&
            self.additions.iter().map(|s|s.chars().count()).sum::<usize>()<=MAX_PERSONALITY_TOTAL
    }
}
fn valid_personality_note(s:&str)->bool{
    !s.trim().is_empty() && s.chars().count()<=MAX_PERSONALITY_NOTE &&
        !s.chars().any(|c|c.is_control() && c!='\n' && c!='\t')
}
fn add_argument<'a>(text:&'a str,username:&str)->Option<&'a str>{
    let mut parts=text.trim().splitn(2,char::is_whitespace);
    let cmd=parts.next()?;
    let ours=cmd=="/add" || cmd.split_once('@').map_or(false,|(name,bot)|name=="/add"&&bot.eq_ignore_ascii_case(username));
    if !ours{return None;}
    Some(parts.next().unwrap_or("").trim())
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    version: u32,
    bot_id: i64,
    saved_at: u64,
    groups: BTreeMap<i64, Group>,
    obsolete: Vec<i64>,
    #[serde(default)]
    personality: Personality,
}
impl Archive {
    fn empty(bot_id: i64) -> Self {
        Self {version:ARCHIVE_VERSION,bot_id,saved_at:0,groups:BTreeMap::new(),obsolete:Vec::new(),personality:Personality{base_prompt:crate::personality::SYSTEM_PROMPT.to_owned(),additions:Vec::new()}}
    }
    fn pattern_count(&self)->usize {
        self.groups.values().flat_map(|g|g.members.values()).filter(|m|m.summary.is_some()).count()
    }
    fn prune_patterns(&mut self,at:u64) {
        for m in self.groups.values_mut().flat_map(|g|g.members.values_mut()) {
            if let Some(s)=&mut m.summary {s.prune(at);}
            m.relationships.prune(at);
        }
    }
    // Optional observations must never prevent saving existing scores/personality.
    fn trim_patterns(&mut self)->bool {
        let mut ids:Vec<_>=self.groups.iter().flat_map(|(chat,g)|g.members.iter().filter_map(move |(user,m)|m.summary.as_ref().map(|s|(s.last_observed_at,*chat,*user)))).collect();
        if ids.is_empty(){return false;}
        ids.sort_unstable();
        let remove=(ids.len()+1)/2;
        for (_,chat,user) in ids.into_iter().take(remove) {
            if let Some(m)=self.groups.get_mut(&chat).and_then(|g|g.members.get_mut(&user)) {m.summary=None;m.relationships=Default::default();}
        }
        true
    }
    fn validate(&self, bot_id:i64) -> Result<()> {
        if !matches!(self.version,1|2|3|ARCHIVE_VERSION) || self.bot_id!=bot_id || self.saved_at>now().saturating_add(300)
            || !self.personality.valid() || self.groups.len()>MAX_GROUPS || self.obsolete.len()>MAX_OLD
            || self.obsolete.iter().any(|id|*id<=0) { bail!("Invalid memory snapshot"); }
        if self.pattern_count()>MAX_PATTERN_MEMBERS {bail!("Too many member summaries");}
        for (id,g) in &self.groups {
            if *id>=0 || g.name.chars().count()>120 || !VIBES.contains(&g.personality.as_str()) || g.members.len()>MAX_MEMBERS || g.inside_jokes.len()>8 || g.inside_jokes.iter().any(|j|!valid_joke(j)) { bail!("Invalid group memory"); }
            for (user,m) in &g.members {
                if *user<=0 || !m.valid(now().saturating_add(300)) || !m.summary.as_ref().map_or(true,|s|s.valid(now().saturating_add(300))) || (m.summary.is_none()&&!m.relationships.is_empty()) || !m.relationships.valid(*user,now().saturating_add(300),|peer|g.members.contains_key(&peer)) { bail!("Invalid member memory"); }
            }
        }
        Ok(())
    }
}
struct State { archive:Archive, pinned:Option<i64> }
pub struct Memory { channel:i64, state:Mutex<State> }

async fn api(http:&Client,token:&str,method:&str,data:Value)->Result<Value>{
    crate::runtime::telegram(http,token,method,data).await
}
// Telegram can return "not found" when a previously deleted backup ID is
// restored with the snapshot. Treat that as already removed, not a retry.
async fn delete_backup(http:&Client,token:&str,channel:i64,id:i64)->bool{
    let res=match http.post(format!("https://api.telegram.org/bot{}/deleteMessage",token))
        .json(&json!({"chat_id":channel,"message_id":id})).send().await {Ok(r)=>r,Err(_)=>return false};
    let status=res.status();
    let body=match res.json::<Value>().await {Ok(v)=>v,Err(_)=>return false};
    body["ok"]==true || (status.as_u16()==400 && body["description"].as_str().map_or(false,|d|d.to_ascii_lowercase().contains("message to delete not found")))
}
async fn download(http:&Client,token:&str,id:&str)->Result<Vec<u8>>{
    let file=api(http,token,"getFile",json!({"file_id":id})).await?;
    let path=file["file_path"].as_str().context("Memory file path missing")?;
    if path.is_empty() || path.starts_with('/') || path.split('/').any(|p|p==".."||p=="."||p.is_empty()) ||
        !path.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'/'|b'_'|b'-'|b'.')) { bail!("Invalid memory file path"); }
    let mut res=http.get(format!("https://api.telegram.org/file/bot{}/{}",token,path)).send().await.map_err(|_|anyhow!("Memory download transport error"))?;
    if !res.status().is_success() || res.content_length().map_or(false,|n|n>MAX_BYTES as u64) { bail!("Memory download failed or oversized"); }
    let mut out=Vec::new();
    while let Some(chunk)=res.chunk().await.map_err(|_|anyhow!("Memory download interrupted"))? {
        if out.len()+chunk.len()>MAX_BYTES { bail!("Memory file too large"); }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}
async fn upload(http:&Client,token:&str,channel:i64,bot_id:i64,bytes:Vec<u8>)->Result<i64>{
    let doc=multipart::Part::bytes(bytes).file_name(FILE).mime_str("application/json")?;
    let form=multipart::Form::new().text("chat_id",channel.to_string()).text("caption",caption(bot_id)).text("disable_notification","true").part("document",doc);
    let res=http.post(format!("https://api.telegram.org/bot{}/sendDocument",token)).multipart(form).send().await.map_err(|_|anyhow!("Memory upload transport error"))?;
    if !res.status().is_success(){bail!("Memory upload HTTP {}",res.status());}
    let data:Value=res.json().await.map_err(|_|anyhow!("Invalid memory upload response"))?;
    if data["ok"]!=true {bail!("Telegram rejected memory upload");}
    data["result"]["message_id"].as_i64().filter(|id|*id>0).context("Missing memory backup message ID")
}
impl Memory {
    pub async fn open(http:&Client,token:&str,channel:i64,bot_id:i64)->Result<Self>{
        let chat=api(http,token,"getChat",json!({"chat_id":channel})).await?;
        if chat["type"]!="channel" || chat["id"].as_i64()!=Some(channel) || chat["username"].as_str().is_some() ||
            chat["active_usernames"].as_array().map_or(false,|v|!v.is_empty()) {bail!("MEMORY_CHANNEL_ID must identify a private channel");}
        let member=api(http,token,"getChatMember",json!({"chat_id":channel,"user_id":bot_id})).await?;
        if member["status"]!="administrator" || member["can_post_messages"]!=true || member["can_edit_messages"]!=true || member["can_delete_messages"]!=true {
            bail!("Memory channel requires bot admin with post, edit and delete permissions");
        }
        let pin=&chat["pinned_message"];
        let (archive,pinned,refresh_prompt)=if pin.is_null() {
            (Archive::empty(bot_id),None,true)
        } else {
            if pin["caption"].as_str()!=Some(caption(bot_id).as_str()) || pin["document"]["file_name"]!=FILE {
                bail!("Unexpected pinned message in memory channel; keep only Momo's latest backup pinned");
            }
            let id=pin["message_id"].as_i64().filter(|v|*v>0).context("Invalid pinned backup ID")?;
            let file=pin["document"]["file_id"].as_str().context("Pinned memory document missing")?;
            let bytes=download(http,token,file).await?;
            let mut archive:Archive=serde_json::from_slice(&bytes).map_err(|_|anyhow!("Invalid memory JSON; refusing to overwrite"))?;
            archive.validate(bot_id)?;
            if archive.obsolete.iter().any(|old|*old>=id) {bail!("Invalid obsolete backup IDs");}
            log::info!("Persistent memory restored ({} groups)",archive.groups.len());
            let refresh=archive.version!=ARCHIVE_VERSION || archive.personality.base_prompt!=crate::personality::SYSTEM_PROMPT;
            archive.version=ARCHIVE_VERSION;
            // The compiled base tracks updates to Momo. Only the owner additions
            // are restored as mutable configuration; a stale base cannot replace it.
            archive.personality.base_prompt=crate::personality::SYSTEM_PROMPT.to_owned();
            (archive,Some(id),refresh)
        };
        let memory=Self{channel,state:Mutex::new(State{archive,pinned})};
        if refresh_prompt {memory.save(http,token).await?;}
        Ok(memory)
    }
    pub async fn due(&self, http:&Client,token:&str)->Result<()>{
        let due={let state=self.state.lock().await; now().saturating_sub(state.archive.saved_at)>=PERIOD};
        if due { self.save(http,token).await?; }
        Ok(())
    }
    pub async fn save(&self,http:&Client,token:&str)->Result<()>{
        let mut state=self.state.lock().await;
        let next=state.archive.clone();
        self.save_locked(http,token,&mut state,next).await
    }
    async fn save_locked(&self,http:&Client,token:&str,state:&mut State,mut next:Archive)->Result<()>{
        let old=state.pinned;
        // Retry obsolete backups first; keep the current one intact.
        let mut unresolved=Vec::new();
        for id in next.obsolete.iter().copied() {
            if Some(id)==old {continue;}
            let _=api(http,token,"unpinChatMessage",json!({"chat_id":self.channel,"message_id":id})).await;
            if !delete_backup(http,token,self.channel,id).await {unresolved.push(id);}
        }
        // A long-running failed deletion must not prevent new memory backups.
        if unresolved.len()>=MAX_OLD {log::warn!("Memory channel has undeletable old backups; owner cleanup required");unresolved.remove(0);}
        if let Some(id)=old {if !unresolved.contains(&id){unresolved.push(id);}}
        next.obsolete=unresolved;
        next.saved_at=now();
        next.prune_patterns(next.saved_at);
        next.validate(next.bot_id)?;
        let mut bytes=serde_json::to_vec(&next)?;
        while bytes.len()>MAX_BYTES {
            if !next.trim_patterns(){bail!("Memory snapshot exceeds size limit");}
            log::warn!("Trimming optional member observations to fit backup size");
            bytes=serde_json::to_vec(&next)?;
        }
        let id=upload(http,token,self.channel,next.bot_id,bytes).await?;
        if let Err(err)=api(http,token,"pinChatMessage",json!({"chat_id":self.channel,"message_id":id,"disable_notification":true})).await {
            let _=api(http,token,"deleteMessage",json!({"chat_id":self.channel,"message_id":id})).await;
            return Err(err);
        }
        state.archive=next;
        state.pinned=Some(id);
        if let Some(old)=old {
            let _=api(http,token,"unpinChatMessage",json!({"chat_id":self.channel,"message_id":old})).await;
            if delete_backup(http,token,self.channel,old).await {
                state.archive.obsolete.retain(|v|*v!=old);
            }else{log::warn!("Old memory backup could not be deleted; check private channel");}
        }
        log::info!("Persistent memory backup saved");
        Ok(())
    }
    pub async fn system_prompt(&self)->String{
        let s=self.state.lock().await;
        crate::personality::compose(&s.archive.personality.additions)
    }
    // Only a new post in the configured private channel can change the global
    // persona. Telegram channel posts may not identify an individual admin,
    // so posting access to this channel is the authorization boundary.
    pub async fn channel_post(&self,http:&Client,token:&str,post:&Value,username:&str)->Result<()>{
        if post["chat"]["type"]!="channel" || post["chat"]["id"].as_i64()!=Some(self.channel) ||
            !post["forward_origin"].is_null() || !post["via_bot"].is_null() || post["from"]["is_bot"]==true {return Ok(());}
        let Some(text)=post["text"].as_str() else{return Ok(())};
        let Some(note)=add_argument(text,username) else{return Ok(())};
        let response=if !valid_personality_note(note){
            "Usage: /add <personality instruction> (1–500 characters).".to_owned()
        }else{
            let mut state=self.state.lock().await;
            if state.archive.personality.additions.iter().any(|s|s.as_str()==note){
                "That personality instruction is already saved.".to_owned()
            }else{
                let mut next=state.archive.clone();
                next.personality.additions.push(note.to_owned());
                if !next.personality.valid(){
                    "Personality storage is full (32 instructions or 6000 characters).".to_owned()
                }else{
                    // Commit the modified archive before acknowledging it. A failed
                    // upload/pin leaves the old in-memory and pinned profile intact.
                    self.save_locked(http,token,&mut state,next).await?;
                    "Personality updated and saved to JSON. Active for new replies.".to_owned()
                }
            }
        };
        api(http,token,"sendMessage",json!({"chat_id":self.channel,"text":response,"disable_notification":true})).await?;
        Ok(())
    }
    pub async fn context(&self,chat:i64,user:i64,language:crate::reply_style::Language,banter:bool,peer:Option<i64>)->Value{
        let s=self.state.lock().await;
        match s.archive.groups.get(&chat){
            Some(g)=>json!({"group":{"name":g.name,"personality":g.personality,"inside_jokes":g.inside_jokes},"current_member":g.members.get(&user).map(|m|json!({"score":m.score,"no_roasts":m.no_roasts,"summary":m.summary.as_ref().map(|s|s.view(now())),"relevant_interaction_pattern":peer.and_then(|p|m.relationships.pattern(p,now())),"learned_profanity":m.learned_profanity.iter().filter(|word|banter&&!m.no_roasts&&language.allows(crate::reply_style::vocabulary_language(word))).collect::<Vec<_>>()}))}),
            None=>Value::Null
        }
    }
    // Identity is observed passively; only direct interactions affect scores.
    pub async fn observe(&self,chat:i64,user:i64,msg:&Value,text:&str,bot_username:&str,direct:bool,role:crate::group_role::Role,bot_id:i64) {
        let mention=format!("@{}",bot_username);
        let cleaned=text.split_whitespace().filter(|word|!word.trim_matches(|c:char|matches!(c,','|'.'|'!'|'?'|':'|';'|'('|')')).eq_ignore_ascii_case(&mention)).collect::<Vec<_>>().join(" ");
        let mut s=self.state.lock().await;
        let at=now();
        observe_profile_with_role(&mut s.archive,chat,user,msg,&cleaned,direct,at,role);
        observe_patterns(&mut s.archive,chat,user,msg,&cleaned,at,bot_id);
    }
    // Optional group customization only; no enable or member enrollment step.
    pub async fn handle(&self,http:&Client,token:&str,chat:i64,user:i64,msg:&Value,text:&str,bot_username:&str,role:crate::group_role::Role)->Result<Option<String>>{
        let mention=format!("@{}",bot_username);
        let cleaned=text.split_whitespace().filter(|word|!word.eq_ignore_ascii_case(&mention)).collect::<Vec<_>>().join(" ");
        let lower=cleaned.trim().to_lowercase();
        let group_action=lower=="clear group jokes" || lower.starts_with("group personality: ") || lower.starts_with("group joke: ");
        if !group_action {return Ok(None);}
        if !role.can_moderate(){return Ok(Some("Only verified group admins can change group memory settings.".to_owned()));}
        // Recheck named privileges at the time of the actual mutation, not
        // merely the conversational role cache. Anonymous authority is supplied
        // by Telegram's sender_chat equal to this group, never a claimed name.
        if role!=crate::group_role::Role::AnonymousAdmin {
            let admins=match tokio::time::timeout(Duration::from_secs(5),api(http,token,"getChatAdministrators",json!({"chat_id":chat}))).await{
                Ok(Ok(value))=>value,
                _=>return Ok(Some("Could not verify admin permissions. Try again.".to_owned())),
            };
            if !admins.as_array().map_or(false,|a|a.iter().any(|m|m["user"]["id"].as_i64()==Some(user)&&matches!(m["status"].as_str(),Some("creator"|"administrator")))){
                return Ok(Some("Only verified group admins can change group memory settings.".to_owned()));
            }
        }else if !crate::group_role::anonymous_admin(msg){return Ok(Some("Could not verify anonymous admin.".to_owned()));}
        let mut s=self.state.lock().await;
        if !s.archive.groups.contains_key(&chat)&&s.archive.groups.len()>=MAX_GROUPS{return Ok(Some("Group memory limit reached.".to_owned()));}
        let g=s.archive.groups.entry(chat).or_insert_with(||Group{name:clip(msg["chat"]["title"].as_str().unwrap_or("Group"),120),personality:"mixed".into(),inside_jokes:Vec::new(),members:BTreeMap::new()});
        g.name=clip(msg["chat"]["title"].as_str().unwrap_or("Group"),120);
        if lower=="clear group jokes" || lower.starts_with("group joke: ") {
            if lower=="clear group jokes" {g.inside_jokes.clear();}
            else {
                let joke=cleaned.split_once(':').map(|(_,v)|v.trim()).unwrap_or("");
                if !valid_joke(joke){return Ok(Some("Use a short non-personal group catchphrase (no handles, numbers, links or private details).".to_owned()));}
                if g.inside_jokes.len()>=8 {return Ok(Some("Eight group jokes maximum; clear group jokes first.".to_owned()));}
                if !g.inside_jokes.iter().any(|j|j.as_str()==joke){g.inside_jokes.push(joke.to_owned());}
            }
            drop(s);
            self.save(http,token).await?;
            return Ok(Some("Group jokes updated.".to_owned()));
        }
        let vibe=lower.strip_prefix("group personality: ").unwrap_or("").trim();
        if !VIBES.contains(&vibe){return Ok(Some(format!("Choose a group personality: {}.",VIBES.join(", "))));}
        g.personality=vibe.to_owned();
        drop(s);
        self.save(http,token).await?;
        Ok(Some("Group personality saved.".to_owned()))
    }

}
#[derive(Debug,PartialEq,Eq,Clone,Copy)]
enum Interaction {Neutral,Friendly,Apology,Insult,Curse,OptOut}
fn tokens(s:&str)->Vec<&str>{
    s.split(|c:char|c.is_whitespace()||c.is_ascii_punctuation()||matches!(c,'…'|'“'|'”'|'‘'|'’'|'।'|'॥')).filter(|w|!w.is_empty()).collect()
}
fn classify(text:&str)->Interaction {
    let text=text.trim();
    if text.is_empty()||text.chars().count()>200||text.contains('@')||text.contains('"')||text.contains('“')||text.contains('”')||text.starts_with('/')||text.contains('\n')||text.contains('?')||text.contains('？'){return Interaction::Neutral;}
    let lower=text.to_lowercase();
    let words=tokens(&lower);
    let normalized=words.join(" ");
    if matches!(normalized.as_str(),"don t roast me"|"dont roast me"|"do not roast me"|"no roasts"|"stop roasting me"|"stop insulting me"|"stop swearing at me"){return Interaction::OptOut;}
    if matches!(normalized.as_str(),"sorry"|"sorry bro"|"sorry man"|"my bad"|"i m sorry"|"i am sorry"|"apologies"|"maaf karna"|"క్షమించు"){return Interaction::Apology;}
    if matches!(normalized.as_str(),"thanks"|"thank you"|"thanks bro"|"thank you bro"|"good bot"|"nice bot"|"well done"|"good job"|"ధన్యవాదాలు"|"shukriya"|"धन्यवाद"){return Interaction::Friendly;}
    if crate::reply_style::greeting_with_insult(text){return Interaction::Insult;}
    if (words.starts_with(&["fuck","you"]) && words.get(2)!=Some(&"are") && words.get(2)!=Some(&"re"))||words.starts_with(&["fuck","off"])||words.starts_with(&["screw","you"])||words.as_slice()==["stfu"] {return Interaction::Curse;}
    let target=if words.starts_with(&["you","are"])||words.starts_with(&["you","re"]) {&words[2..]}
        else if words.starts_with(&["you"]) {&words[1..]}else if words.len()<=2 {&words[..]}else {&[]};
    let target=if target.first()==Some(&"a")||target.first()==Some(&"an"){&target[1..]}else{target};
    let target=if target.len()>1&&matches!(target[0],"fucking"|"damn"|"bloody"){&target[1..]}else{target};
    if target.len()==1&&INSULTS.contains(&target[0]) {
        let vulgar=words.iter().any(|w|PROFANITY.contains(w)||matches!(*w,"madarchod"|"maderchod"|"motherchod"|"motherchodh"|"matherchod"|"matherchodh"|"behenchod"|"bhenchod"|"chutiya"|"chutia"|"chutiye"));
        return if vulgar {Interaction::Curse}else{Interaction::Insult};
    }
    Interaction::Neutral
}
pub fn is_banter(text:&str)->bool{
    matches!(classify(text),Interaction::Insult|Interaction::Curse)||matches!(text.trim().to_lowercase().as_str(),"roast me"|"roast me hard")
}
pub fn strong_attack(text:&str)->bool{
    let lower=text.to_lowercase();
    let w=tokens(&lower);
    w.starts_with(&["fuck","you"])||w.starts_with(&["fuck","off"])||w.starts_with(&["screw","you"])||
        (matches!(classify(text),Interaction::Curse|Interaction::Insult)&&!crate::reply_style::greeting_with_insult(text))
}
#[cfg(test)]
fn observe_profile(archive:&mut Archive,chat:i64,user:i64,msg:&Value,text:&str,direct:bool,at:u64){
    observe_profile_with_role(archive,chat,user,msg,text,direct,at,crate::group_role::Role::Member);
}
fn observe_profile_with_role(archive:&mut Archive,chat:i64,user:i64,msg:&Value,text:&str,direct:bool,at:u64,role:crate::group_role::Role) {
    if chat>=0||user<=0{return;}
    if !archive.groups.contains_key(&chat)&&archive.groups.len()>=MAX_GROUPS{return;}
    let g=archive.groups.entry(chat).or_insert_with(||Group{name:clip(msg["chat"]["title"].as_str().unwrap_or("Group"),120),personality:"mixed".into(),inside_jokes:Vec::new(),members:BTreeMap::new()});
    g.name=clip(msg["chat"]["title"].as_str().unwrap_or("Group"),120);
    if !g.members.contains_key(&user)&&g.members.len()>=MAX_MEMBERS{return;}
    let m=g.members.entry(user).or_default();
    refresh(m,msg);
    if !direct||!msg["forward_origin"].is_null()||!msg["via_bot"].is_null(){return;}
    let Some(id)=msg["message_id"].as_i64().filter(|id|*id>m.last_message_id) else{return;};
    let Some(sent)=msg["date"].as_u64() else{return;};
    if sent>at.saturating_add(10)||at.saturating_sub(sent)>600{return;}
    m.last_message_id=id;
    // Privileged scores remain unchanged, including decay; an unknown role is
    // also fail-safe. Update interaction time so a demotion does not count
    // active admin time as inactivity. Opt-out is honored for every role.
    if !role.score_mutable(){
        let can_learn=m.last_interaction==0||at.saturating_sub(m.last_interaction)>=SCORE_COOLDOWN;
        m.last_interaction=at;
        if classify(text)==Interaction::OptOut{m.no_roasts=true;}
        if can_learn&&role==crate::group_role::Role::Admin&&matches!(classify(text),Interaction::Insult|Interaction::Curse){
            let lower=text.to_lowercase();m.learn(&tokens(&lower));
        }
        return;
    }
    let previous_score=m.score;
    let ready=m.last_score_update==0||at.saturating_sub(m.last_score_update)>=SCORE_COOLDOWN;
    m.decay(at);
    m.last_interaction=at;
    let interaction=classify(text);
    if interaction==Interaction::OptOut {
        m.no_roasts=true;
    }else if ready {
        let delta=match interaction {
            Interaction::Friendly=>-1,Interaction::Apology=>-2,
            Interaction::Insult|Interaction::Curse=>{
                let repeat=m.last_provocation>0&&at.saturating_sub(m.last_provocation)<=REPEAT_WINDOW;
                m.last_provocation=at;
                if repeat{3}else if interaction==Interaction::Curse{2}else{1}
            },_=>0
        };
        if matches!(interaction,Interaction::Insult|Interaction::Curse){
            let lower=text.to_lowercase();
            m.learn(&tokens(&lower));
        }
        if delta!=0 {
            m.score=(i16::from(m.score)+delta).clamp(1,10) as u8;
            m.last_score_update=at;
        }
    }
    if m.score!=previous_score{m.last_score_update=at;}
}
fn observe_patterns(archive:&mut Archive,chat:i64,user:i64,msg:&Value,text:&str,at:u64,bot_id:i64) {
    use crate::member_patterns::{eligible,directed_signal,target_user};
    if chat>=0||user<=0||user==bot_id||!eligible(msg,text,at){return;}
    let Some(group)=archive.groups.get(&chat) else{return;};
    let Some(member)=group.members.get(&user) else{return;};
    if member.summary.is_none()&&archive.pattern_count()>=MAX_PATTERN_MEMBERS{return;}
    let peer=target_user(msg,bot_id).filter(|id|*id!=user&&group.members.contains_key(id));
    let Some(m)=archive.groups.get_mut(&chat).and_then(|g|g.members.get_mut(&user)) else{return;};
    if m.summary.get_or_insert_with(Default::default).observe(msg,text,at) {
        if let Some(peer)=peer {if let Some(delta)=directed_signal(msg,text,peer){m.relationships.record(peer,delta,at);}}
    }
}
fn refresh(m:&mut Member,msg:&Value) {
    let first=msg["from"]["first_name"].as_str().unwrap_or("member");
    let last=msg["from"]["last_name"].as_str().unwrap_or("");
    m.name=clip(&format!("{} {}",first,last).trim().chars().filter(|c|!c.is_control()).collect::<String>(),80);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(id:i64,at:u64)->Value{json!({"message_id":id,"date":at,"chat":{"title":"Test"},"from":{"first_name":"One"}})}
    #[test]fn observations_survive_json_roundtrip_and_stay_group_local(){
        let at=now();
        let mut a=Archive::empty(42);
        let g=a.groups.entry(-1001).or_insert_with(||Group{personality:"mixed".into(),..Group::default()});
        g.members.insert(7,Member::default());g.members.insert(8,Member::default());
        for i in 1..=3 {
            let t=at.saturating_sub(180)+i*60;
            let msg=json!({"message_id":i,"date":t,"from":{"id":7,"is_bot":false},"reply_to_message":{"from":{"id":8,"is_bot":false}}});
            observe_patterns(&mut a,-1001,7,&msg,"thanks",t,42);
        }
        let saved=serde_json::to_vec(&a).unwrap();
        let mut b:Archive=serde_json::from_slice(&saved).unwrap();
        b.validate(42).unwrap();
        assert_eq!(b.groups[&-1001].members[&7].relationships.pattern(8,at),Some("repeated friendly exchanges"));
        assert!(b.groups[&-1001].members[&8].summary.is_none());
        assert!(b.trim_patterns());
        assert!(b.groups[&-1001].members[&7].summary.is_none());
        assert_eq!(b.groups[&-1001].members[&7].score,BASE_SCORE);
    }
    #[test]fn stable_identity_and_group_isolation(){
        let mut a=Archive::empty(42);
        let g=a.groups.entry(-1001).or_insert_with(||Group{personality:"mixed".into(),..Group::default()});
        let member=g.members.entry(7).or_default();
        refresh(member,&json!({"from":{"first_name":"Old"}}));
        member.score=7;
        refresh(member,&json!({"from":{"first_name":"New"}}));
        assert_eq!(g.members[&7].name,"New");
        assert_eq!(g.members[&7].score,7);
        assert!(a.groups.get(&-1002).is_none());
        let restored:Archive=serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
        assert!(restored.validate(42).is_ok());
        assert!(restored.validate(43).is_err());
    }
    #[test]fn joke_validation(){assert!(valid_joke("The floor is lava!"));assert!(!valid_joke("@member 123"));assert!(!valid_joke("https://example.org"));}
    #[test]fn score_and_learning_are_bounded(){
        let mut a=Archive::empty(42);
        let at=10000;
        observe_profile(&mut a,-1001,7,&event(1,at),"fuck you matherchodh",true,at);
        assert_eq!(a.groups[&-1001].members[&7].score,5);
        assert_eq!(a.groups[&-1001].members[&7].learned_profanity,vec!["fuck".to_owned()]);
        observe_profile(&mut a,-1001,7,&event(2,at+1),"fuck you",true,at+1);
        assert_eq!(a.groups[&-1001].members[&7].score,5);
        observe_profile(&mut a,-1001,7,&event(3,at+61),"fuck you",true,at+61);
        assert_eq!(a.groups[&-1001].members[&7].score,8);
        observe_profile(&mut a,-1001,7,&event(4,at+122),"fuck off",true,at+122);
        assert_eq!(a.groups[&-1001].members[&7].score,10);
        observe_profile(&mut a,-1001,7,&event(4,at+183),"sorry",true,at+183);
        assert_eq!(a.groups[&-1001].members[&7].score,10);
        observe_profile(&mut a,-1001,7,&event(5,at+183),"sorry",true,at+183);
        assert_eq!(a.groups[&-1001].members[&7].score,8);
        observe_profile(&mut a,-1001,7,&event(6,at+184),"don't roast me",true,at+184);
        assert!(a.groups[&-1001].members[&7].no_roasts);
        let later=at+184+10*DECAY_INTERVAL;
        observe_profile(&mut a,-1001,7,&event(7,later),"hello",true,later);
        assert_eq!(a.groups[&-1001].members[&7].score,3);
        observe_profile(&mut a,-1002,7,&event(1,at),"fuck you",false,at);
        assert_eq!(a.groups[&-1002].members[&7].score,3);
        let m=a.groups.get_mut(&-1001).unwrap().members.get_mut(&7).unwrap();
        m.learn(PROFANITY);
        assert_eq!(m.learned_profanity.len(),MAX_PROFANITY);
        assert!(m.valid(later));
    }
    #[test]fn ambiguous_or_serious_messages_are_neutral(){
        for text in ["the game is fucking bad","you are fucking awesome","What does fuck you mean?","I hate BJP","I support Congress","he said fuck you","sex education","fuck is a word"]{
            assert_eq!(classify(text),Interaction::Neutral,"{}",text);
        }
        assert_eq!(classify("fuck you matherchodh"),Interaction::Curse);
        assert_eq!(classify("you are stupid"),Interaction::Insult);
        assert_eq!(classify("thank you"),Interaction::Friendly);
        let mut a=Archive::empty(42);
        let mut msg=event(1,1000);msg["forward_origin"]=json!({"type":"user"});
        observe_profile(&mut a,-1,1,&msg,"fuck you",true,1000);
        assert_eq!(a.groups[&-1].members[&1].score,3);
    }
    #[test]fn migrates_old_profiles_without_losing_ids_or_opt_out(){
        let old=json!({"version":1,"bot_id":42,"saved_at":0,"groups":{"-1001":{"name":"Test","personality":"mixed","members":{"7":{"nickname":"Old","username":"old","humour":"no roasts","language":"english","interests":["gaming"]}}}},"obsolete":[],"personality":{"additions":["keep it short"]}});
        let a:Archive=serde_json::from_value(old).unwrap();
        assert!(a.validate(42).is_ok());
        let m=&a.groups[&-1001].members[&7];
        assert_eq!(m.name,"Old");assert_eq!(m.score,3);assert!(m.no_roasts);
        let snapshot=serde_json::to_value(&a).unwrap();
        let member=&snapshot["groups"]["-1001"]["members"]["7"];
        assert!(member.get("interests").is_none());assert!(member.get("humour").is_none());
        assert_eq!(a.personality.additions,vec!["keep it short".to_owned()]);
    }
    #[test]fn personality_command_and_legacy_json(){
        assert_eq!(add_argument("/add be more direct", "momo"),Some("be more direct"));
        assert_eq!(add_argument("/add@MOMO  be funny", "momo"),Some("be funny"));
        assert_eq!(add_argument("/add", "momo"),Some(""));
        assert_eq!(add_argument("/add@other anything", "momo"),None);
        assert_eq!(add_argument("/address anything", "momo"),None);
        let old=json!({"version":1,"bot_id":42,"saved_at":0,"groups":{},"obsolete":[]});
        let mut archive:Archive=serde_json::from_value(old).unwrap();
        assert!(archive.validate(42).is_ok());
        archive.personality.additions.push("Keep the jokes short.".into());
        let restored:Archive=serde_json::from_slice(&serde_json::to_vec(&archive).unwrap()).unwrap();
        assert_eq!(restored.personality.additions,vec!["Keep the jokes short.".to_owned()]);
        assert!(crate::personality::compose(&restored.personality.additions).contains("Keep the jokes short."));
        assert!(!valid_personality_note(&"x".repeat(501)));
    }
    #[test]fn profanity_language_buckets_migrate_and_roundtrip(){
        let old=json!({"name":"One","score":5,"learned_profanity":["fuck","bakwas","vedhava"]});
        let member:Member=serde_json::from_value(old).unwrap();
        let json=serde_json::to_value(&member).unwrap();
        assert_eq!(json["learned_profanity"]["english"],json!(["fuck"]));
        assert_eq!(json["learned_profanity"]["hindi"],json!(["bakwas"]));
        assert_eq!(json["learned_profanity"]["telugu"],json!(["vedhava"]));
        let restored:Member=serde_json::from_value(json).unwrap();
        assert_eq!(restored.score,5);
        assert!(restored.valid(100));
        assert_eq!(restored.learned_profanity.len(),3);
        assert!(serde_json::from_value::<Member>(json!({"learned_profanity":{"english":["bakwas"]}})).is_err());
    }
    #[test]fn protected_roles_preserve_scores_and_demotion_resumes(){
        use crate::group_role::Role;
        let mut a=Archive::empty(42);let at=10000;
        observe_profile(&mut a,-1001,7,&event(1,at),"fuck you",true,at);
        assert_eq!(a.groups[&-1001].members[&7].score,5);
        observe_profile_with_role(&mut a,-1001,7,&event(2,at+61),"fuck you",true,at+61,Role::Admin);
        observe_profile_with_role(&mut a,-1001,7,&event(3,at+122),"fuck you",true,at+122,Role::Owner);
        observe_profile_with_role(&mut a,-1001,7,&event(4,at+183),"fuck you",true,at+183,Role::Unknown);
        assert_eq!(a.groups[&-1001].members[&7].score,5);
        observe_profile_with_role(&mut a,-1001,7,&event(5,at+184),"don't roast me",true,at+184,Role::Admin);
        assert!(a.groups[&-1001].members[&7].no_roasts);
        observe_profile_with_role(&mut a,-1001,7,&event(6,at+400),"fuck you",true,at+400,Role::Member);
        assert_eq!(a.groups[&-1001].members[&7].score,7);
    }
    #[test]fn invalid_snapshot_rejected(){
        let mut a=Archive::empty(42);
        a.version=999;
        assert!(a.validate(42).is_err());
        assert!(serde_json::from_str::<Archive>("{").is_err());
    }
}
