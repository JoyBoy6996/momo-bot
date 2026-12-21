use anyhow::{anyhow, bail, Context, Result};
use reqwest::{Client, multipart};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::{SystemTime, UNIX_EPOCH, Duration}};
use tokio::sync::Mutex;

const PERIOD: u64 = 6 * 60 * 60;
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_GROUPS: usize = 128;
const MAX_MEMBERS: usize = 128;
const MAX_OLD: usize = 8;
const FILE: &str = "momo_memory.json";
const INTERESTS: &[&str] = &["gaming","technology","programming","coding","music","movies","anime","sports","cricket","football","photography","art","books","science","history","travel","cooking","fitness","cars","android","computers","chess"];
const LANGUAGES: &[&str] = &["english","telugu","hindi","tamil","kannada","malayalam","urdu","bengali","marathi","mixed","hinglish","teluglish"];
const HUMOUR: &[&str] = &["light","savage","sarcastic","chaotic","deadpan","no roasts"];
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

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Member {
    nickname: String,
    username: String,
    language: String,
    humour: String,
    interests: Vec<String>,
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
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    version: u32,
    bot_id: i64,
    saved_at: u64,
    groups: BTreeMap<i64, Group>,
    obsolete: Vec<i64>,
}
impl Archive {
    fn empty(bot_id: i64) -> Self {
        Self {version:1,bot_id,saved_at:0,groups:BTreeMap::new(),obsolete:Vec::new()}
    }
    fn validate(&self, bot_id:i64) -> Result<()> {
        if self.version!=1 || self.bot_id!=bot_id || self.saved_at>now().saturating_add(300)
            || self.groups.len()>MAX_GROUPS || self.obsolete.len()>MAX_OLD
            || self.obsolete.iter().any(|id|*id<=0) { bail!("Invalid memory snapshot"); }
        for (id,g) in &self.groups {
            if *id>=0 || g.name.chars().count()>120 || !VIBES.contains(&g.personality.as_str()) || g.members.len()>MAX_MEMBERS || g.inside_jokes.len()>8 || g.inside_jokes.iter().any(|j|!valid_joke(j)) { bail!("Invalid group memory"); }
            for (user,m) in &g.members {
                if *user<=0 || m.nickname.chars().count()>80 || m.username.chars().count()>80 ||
                    (!m.language.is_empty() && !LANGUAGES.contains(&m.language.as_str())) ||
                    (!m.humour.is_empty() && !HUMOUR.contains(&m.humour.as_str())) ||
                    m.interests.len()>INTERESTS.len() || m.interests.iter().any(|x|!INTERESTS.contains(&x.as_str())) { bail!("Invalid member memory"); }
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
        let (archive,pinned)=if pin.is_null() {
            (Archive::empty(bot_id),None)
        } else {
            if pin["caption"].as_str()!=Some(caption(bot_id).as_str()) || pin["document"]["file_name"]!=FILE {
                bail!("Unexpected pinned message in memory channel; keep only Momo's latest backup pinned");
            }
            let id=pin["message_id"].as_i64().filter(|v|*v>0).context("Invalid pinned backup ID")?;
            let file=pin["document"]["file_id"].as_str().context("Pinned memory document missing")?;
            let bytes=download(http,token,file).await?;
            let archive:Archive=serde_json::from_slice(&bytes).map_err(|_|anyhow!("Invalid memory JSON; refusing to overwrite"))?;
            archive.validate(bot_id)?;
            if archive.obsolete.iter().any(|old|*old>=id) {bail!("Invalid obsolete backup IDs");}
            log::info!("Persistent memory restored ({} groups)",archive.groups.len());
            (archive,Some(id))
        };
        let memory=Self{channel,state:Mutex::new(State{archive,pinned})};
        if pinned.is_none() {memory.save(http,token).await?;}
        Ok(memory)
    }
    pub async fn due(&self, http:&Client,token:&str)->Result<()>{
        let due={let state=self.state.lock().await; now().saturating_sub(state.archive.saved_at)>=PERIOD};
        if due { self.save(http,token).await?; }
        Ok(())
    }
    pub async fn save(&self,http:&Client,token:&str)->Result<()>{
        let mut state=self.state.lock().await;
        let mut next=state.archive.clone();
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
        next.validate(next.bot_id)?;
        let bytes=serde_json::to_vec_pretty(&next)?;
        if bytes.len()>MAX_BYTES {bail!("Memory snapshot exceeds size limit");}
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
    pub async fn context(&self,chat:i64,user:i64)->Value{
        let s=self.state.lock().await;
        match s.archive.groups.get(&chat){
            Some(g)=>json!({"group":{"name":g.name,"personality":g.personality,"inside_jokes":g.inside_jokes},"current_member":g.members.get(&user)}),
            None=>Value::Null
        }
    }
    // Explicit preferences only. No ambient profiling, political beliefs, health
    // details, raw transcripts, or AI-generated judgments of a person.
    pub async fn handle(&self,http:&Client,token:&str,chat:i64,user:i64,msg:&Value,text:&str,bot_username:&str)->Result<Option<String>>{
        let mention=format!("@{}",bot_username);
        let cleaned=text.split_whitespace().filter(|word|!word.eq_ignore_ascii_case(&mention)).collect::<Vec<_>>().join(" ");
        let lower=cleaned.trim().to_lowercase();
        let group_action=matches!(lower.as_str(),"enable group memory"|"disable group memory"|"clear group jokes") || lower.starts_with("group personality: ") || lower.starts_with("group joke: ");
        if group_action {
            let admins=api(http,token,"getChatAdministrators",json!({"chat_id":chat})).await?;
            if !admins.as_array().map_or(false,|a|a.iter().any(|m|m["user"]["id"].as_i64()==Some(user))) {
                return Ok(Some("Only group admins can change group memory.".to_owned()));
            }
            let mut s=self.state.lock().await;
            if lower=="disable group memory" {
                s.archive.groups.remove(&chat);
                drop(s);
                self.save(http,token).await?;
                return Ok(Some("Group memory disabled and removed from the latest backup. Ask the channel owner to remove any undeletable older copies.".to_owned()));
            }
            if lower=="enable group memory" {
                if !s.archive.groups.contains_key(&chat) && s.archive.groups.len()>=MAX_GROUPS {return Ok(Some("Group memory limit reached.".to_owned()));}
                s.archive.groups.entry(chat).or_insert_with(||Group{name:clip(msg["chat"]["title"].as_str().unwrap_or("Group"),120),personality:"mixed".to_owned(),inside_jokes:Vec::new(),members:BTreeMap::new()});
                drop(s);
                self.save(http,token).await?;
                return Ok(Some("Long-term memory is enabled. Members can opt in by mentioning me and saying 'remember me'. I store only their shared chat preferences in a private backup channel and send relevant preferences to the AI provider. To withdraw, say 'stop remembering me'. No sensitive details or chat transcripts are backed up.".to_owned()));
            }
            if lower=="clear group jokes" || lower.starts_with("group joke: ") {
                let Some(g)=s.archive.groups.get_mut(&chat) else{return Ok(Some("Enable group memory first.".to_owned()));};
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
            let Some(g)=s.archive.groups.get_mut(&chat) else{return Ok(Some("Ask a group admin to enable group memory first.".to_owned()));};
            g.personality=vibe.to_owned();
            drop(s);
            self.save(http,token).await?;
            return Ok(Some("Group personality saved.".to_owned()));
        }
        let mut s=self.state.lock().await;
        let Some(g)=s.archive.groups.get_mut(&chat) else {
            return Ok(if lower=="remember me" {Some("Ask a group admin to enable group memory first.".to_owned())}else{None});
        };
        if lower=="stop remembering me" {
            g.members.remove(&user);
            drop(s);
            self.save(http,token).await?;
            return Ok(Some("Your profile is removed from the latest backup. Ask the channel owner to remove any undeletable older copies.".to_owned()));
        }
        if lower=="remember me" {
            if !g.members.contains_key(&user) && g.members.len()>=MAX_MEMBERS {return Ok(Some("Member memory limit reached.".to_owned()));}
            let m=g.members.entry(user).or_default();
            refresh(m,msg);
            drop(s);
            self.save(http,token).await?;
            return Ok(Some("I'll remember your ID and chat preferences across restarts. Try 'my language is Telugu', 'my interests are gaming and technology', or 'my humour is savage' when talking to me.".to_owned()));
        }
        // Update the display name without changing the permanent numeric key.
        g.name=clip(msg["chat"]["title"].as_str().unwrap_or("Group"),120);
        let Some(m)=g.members.get_mut(&user) else {return Ok(None)};
        refresh(m,msg);
        let preference=lower.strip_prefix("remember ").unwrap_or(&lower);
        if let Some(v)=preference.strip_prefix("my language is ") {
            let v=v.trim_matches(|c:char|c=='.'||c=='!'||c.is_whitespace());
            if LANGUAGES.contains(&v){m.language=v.to_owned();return Ok(Some("Language preference remembered.".to_owned()));}
        }
        if let Some(v)=preference.strip_prefix("my humour is ").or_else(||preference.strip_prefix("my humor is ")) {
            let v=v.trim_matches(|c:char|c=='.'||c=='!'||c.is_whitespace());
            if HUMOUR.contains(&v){m.humour=v.to_owned();return Ok(Some("Humour preference remembered.".to_owned()));}
        }
        if let Some(v)=preference.strip_prefix("my interests are ").or_else(||preference.strip_prefix("i like ")) {
            for item in v.split(|c:char|!c.is_ascii_alphabetic()){
                if INTERESTS.contains(&item) && !m.interests.iter().any(|i|i.as_str()==item){m.interests.push(item.to_owned());}
            }
            if preference.starts_with("my interests are "){return Ok(Some("Supported interests remembered.".to_owned()));}
        }
        Ok(None)
    }
}
fn refresh(m:&mut Member,msg:&Value) {
    m.nickname=clip(msg["from"]["first_name"].as_str().unwrap_or("member"),80);
    m.username=clip(msg["from"]["username"].as_str().unwrap_or(""),80);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]fn stable_identity_and_group_isolation(){
        let mut a=Archive::empty(42);
        let g=a.groups.entry(-1001).or_insert_with(||Group{personality:"mixed".into(),..Group::default()});
        let member=g.members.entry(7).or_default();
        refresh(member,&json!({"from":{"first_name":"Old","username":"old"}}));
        member.humour="savage".into();
        refresh(member,&json!({"from":{"first_name":"New","username":"new"}}));
        assert_eq!(g.members[&7].nickname,"New");
        assert_eq!(g.members[&7].humour,"savage");
        assert!(a.groups.get(&-1002).is_none());
        let restored:Archive=serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
        assert!(restored.validate(42).is_ok());
        assert!(restored.validate(43).is_err());
    }
    #[test]fn joke_validation(){assert!(valid_joke("The floor is lava!"));assert!(!valid_joke("@member 123"));assert!(!valid_joke("https://example.org"));}
    #[test]fn invalid_snapshot_rejected(){
        let mut a=Archive::empty(42);
        a.version=2;
        assert!(a.validate(42).is_err());
        assert!(serde_json::from_str::<Archive>("{").is_err());
    }
}
