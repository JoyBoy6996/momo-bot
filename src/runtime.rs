use anyhow::{anyhow, bail, Context, Result};
use hyper::{body::HttpBody, service::{make_service_fn, service_fn}, Body, Method, Request, Response, Server, StatusCode};
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet, VecDeque}, convert::Infallible, env, net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore};

const HISTORY: usize = 20;
const RECENT: usize = 20;
const MAX_CHATS: usize = 256;
const MAX_BODY: usize = 1024 * 1024;
const MAX_SEEN: usize = 4096;

#[derive(Default)]
struct Chat {
    turns: VecDeque<(String, String)>,
    recent: VecDeque<String>,
    topic: crate::topic::State,
    roles: crate::group_role::Cache,
    defense: crate::owner_defense::State,
}
#[derive(Default)]
struct Seen {
    pending: HashSet<i64>,
    done: HashSet<i64>,
    order: VecDeque<i64>,
    retries: HashMap<i64,u8>,
}
struct App {
    http: reqwest::Client,
    token: String,
    key: String,
    provider: String,
    tavily_key: Option<String>,
    model: String,
    max_tokens: u32,
    secret: String,
    bot_id: i64,
    username: String,
    chats: Mutex<HashMap<i64, Arc<Mutex<Chat>>>>,
    seen: Mutex<Seen>,
    slots: Semaphore,
    memory: Option<crate::memory::Memory>,
    cloudflare_account: Option<String>,
    gemini_fallback: Option<(String,String,u32)>,
    cloudflare_fallback: Option<(String,String,u32)>,
    topic_activation: bool,
    owner_defense: bool,
}

fn bounded(s: &str, limit: usize) -> String { s.chars().take(limit).collect() }
fn push<T>(queue: &mut VecDeque<T>, value: T, limit: usize) {
    queue.push_back(value);
    while queue.len() > limit { queue.pop_front(); }
}
// Read only final assistant text; never expose internal reasoning/tool records.
fn parse_research_response(body: &Value) -> Result<String> {
    let mut parts = Vec::new();
    let mut links = Vec::new();
    if let Some(items) = body["output"].as_array() {
        for item in items {
            if item["type"] != "message" || item["role"] != "assistant" { continue; }
            if let Some(contents) = item["content"].as_array() {
                for content in contents {
                    if content["type"] != "output_text" { continue; }
                    if let Some(text) = content["text"].as_str() { parts.push(text); }
                    if let Some(annotations) = content["annotations"].as_array() {
                        for annotation in annotations {
                            if annotation["type"] != "url_citation" { continue; }
                            if let Some(url) = annotation["url"].as_str() {
                                if (url.starts_with("https://") || url.starts_with("http://"))
                                    && url.chars().count() <= 500 && !url.chars().any(char::is_whitespace)
                                    && !links.contains(&url) && links.len() < 5 { links.push(url); }
                            }
                        }
                    }
                }
            }
        }
    }
    let text = parts.join("\n");
    if text.trim().is_empty() { bail!("Empty Grok answer"); }
    let mut footer = String::new();
    if !links.is_empty() {
        footer.push_str("\n\nSources:\n");
        for url in links {
            let line = format!("{}\n",url);
            if footer.chars().count() + line.chars().count() > 1500 { break; }
            footer.push_str(&line);
        }
    }
    if body["status"] == "incomplete" { footer.push_str("\n(Response incomplete.)"); }
    let available = 3800usize.saturating_sub(footer.chars().count());
    Ok(format!("{}{}", bounded(text.trim(), available),footer))
}
// Use the same context contract for both AI providers. History is background
// data, not a sequence of active requests or examples of the desired style.
fn context_input(chat: &Chat, current: &str, quote: Option<&str>, long_term: Value) -> String {
    let history = chat.turns.iter().map(|(u,a)| json!({"user":u,"assistant":a})).collect::<Vec<_>>();
    let ambient = chat.recent.iter().collect::<Vec<_>>();
    json!({
        "previous_exchanges": history,
        "ambient_group_context": ambient,
        "quoted_reply": quote,
        "current_addressed_message": current,
        "long_term_memory": long_term
    }).to_string()
}
fn entity_text(text: &str, offset: usize, len: usize) -> Option<String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let end = offset.checked_add(len)?;
    String::from_utf16(units.get(offset..end)?).ok()
}
fn targets(msg: &Value, text: &str, bot_id: i64, username: &str) -> bool {
    if msg["chat"]["type"] == "private" { return true; }
    if msg["reply_to_message"]["from"]["id"].as_i64() == Some(bot_id) { return true; }
    let mention = format!("@{}", username);
    msg["entities"].as_array().map_or(false, |entities| entities.iter().any(|e| {
        match e["type"].as_str() {
            Some("text_mention") => e["user"]["id"].as_i64() == Some(bot_id),
            Some("mention") | Some("bot_command") => {
                let piece = e["offset"].as_u64().zip(e["length"].as_u64())
                    .and_then(|(o,l)| entity_text(text, o as usize, l as usize));
                piece.map_or(false, |p| {
                    if e["type"] == "bot_command" {
                        p.split_once('@').map_or(false, |(_, u)| u.eq_ignore_ascii_case(username))
                    } else { p.eq_ignore_ascii_case(&mention) }
                })
            }
            _ => false
        }
    }))
}
// Only complete acknowledgements are eligible. Questions, negations and
// messages that merely begin with "ok" are still normal AI requests.
fn acknowledgement(text:&str)->bool{
    let trimmed=text.trim();
    if trimmed.is_empty() || trimmed.chars().count()>50 || trimmed.contains('?') || trimmed.contains('？'){return false;}
    if matches!(trimmed,"👍"|"👌"|"✅"|"🙏"|"👍🏻"|"👍🏼"|"👍🏽"|"👍🏾"|"👍🏿"){return true;}
    let normalized=trimmed.to_lowercase();
    let normalized=normalized.trim_end_matches(|c:char|c.is_whitespace()||matches!(c,'.'|'!'|','|'👍'|'👌'|'✅'|'🙏'|'🙂'|'😊'|'❤'|'\u{fe0f}'));
    let normalized=normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    matches!(normalized.as_str(),
        "ok"|"okay"|"okey"|"okk"|"okkk"|"k"|"kk"|"done"|"ok done"|"okay done"|"ok. done"|"okay. done"|
        "thanks"|"thank you"|"thanks bro"|"thank you bro"|"thx"|"ty"|"ok thanks"|"okay thanks"|
        "got it"|"gotcha"|"understood"|"noted"|"alright"|"all right"|"cool"|"nice"|
        "ok bro"|"okay bro"|"done bro"|"ok sir"|"okay sir"|"done sir"|
        "sare"|"sare bro"|"sare anna"|"sarē"|"సరే"|"సరే అన్నా"|"అర్థమైంది"|"ధన్యవాదాలు"|
        "theek hai"|"thik hai"|"ठीक है"|"shukriya"|"धन्यवाद"|"समझ गया")
}
fn reaction_only(msg:&Value,text:&str,bot_id:i64)->bool{
    msg["reply_to_message"]["from"]["id"].as_i64()==Some(bot_id) &&
        msg["forward_origin"].is_null() && msg["via_bot"].is_null() && acknowledgement(text)
}
fn command(text: &str, username: &str) -> Option<String> {
    let first = text.split_whitespace().next()?;
    if !first.starts_with('/') { return None; }
    if let Some((name, target)) = first.split_once('@') {
        if !target.eq_ignore_ascii_case(username) { return Some(String::new()); }
        return Some(name.to_owned());
    }
    Some(first.to_owned())
}
fn sender(msg: &Value) -> String {
    let user = &msg["from"];
    if let Some(name) = user["username"].as_str() { return format!("@{}", bounded(name, 80)); }
    bounded(user["first_name"].as_str().unwrap_or("member"), 80)
}
impl App {
    async fn telegram(&self, method: &str, data: Value) -> Result<Value> {
        telegram(&self.http, &self.token, method, data).await
    }
    async fn send(&self, chat_id: i64, msg_id: i64, thread: Option<i64>, text: &str) -> Result<()> {
        let mut payload=message_payload(chat_id,msg_id,thread,text);
        let mut removed_reply=false;
        let mut waited=false;
        loop {
            match self.telegram("sendMessage",payload.clone()).await {
                Ok(_) => return Ok(()),
                Err(err) => {
                    let Some(failure)=err.downcast_ref::<TelegramFailure>() else{return Err(err)};
                    if failure.status==400 && failure.reason=="reply target missing" && !removed_reply {
                        // Retry within the same topic, never silently move a topic reply to General.
                        if let Some(obj)=payload.as_object_mut(){obj.remove("reply_parameters");}
                        removed_reply=true;
                        continue;
                    }
                    if failure.status==429 && !waited {
                        if let Some(seconds)=failure.retry_after.filter(|n|*n<=8) {
                            waited=true;
                            tokio::time::sleep(Duration::from_secs(seconds.max(1))).await;
                            continue;
                        }
                    }
                    return Err(err);
                }
            }
        }
    }
    async fn chat_state(&self, id: i64) -> Option<Arc<Mutex<Chat>>> {
        let mut chats = self.chats.lock().await;
        if let Some(chat) = chats.get(&id) { return Some(chat.clone()); }
        if chats.len() >= MAX_CHATS {
            let old = chats.iter().find(|(_,c)| Arc::strong_count(c)==1).map(|(id,_)| *id)?;
            chats.remove(&old);
        }
        let chat = Arc::new(Mutex::new(Chat::default()));
        chats.insert(id, chat.clone());
        Some(chat)
    }
    async fn grok(&self, input: &str, system_prompt: &str, allow_search:bool) -> Result<String> {
        let messages = vec![
            json!({"role":"system","content":system_prompt}),
            json!({"role":"user","content":input}),
        ];
        let mut request = json!({"model":self.model,"input":messages,"max_output_tokens":if allow_search{self.max_tokens}else{self.max_tokens.min(768)},"stream":false,"store":false});
        if allow_search {request["tools"]=json!([{"type":"web_search"}]);request["tool_choice"]=json!("auto");}
        let res = self.http.post("https://api.x.ai/v1/responses")
            .timeout(Duration::from_secs(90))
            .bearer_auth(&self.key)
            .json(&request)
            .send().await.map_err(|_| anyhow!("Grok transport error"))?;
        if !res.status().is_success() { bail!("Grok HTTP {}",res.status()); }
        let body: Value = res.json().await.map_err(|_| anyhow!("Invalid Grok response"))?;
        parse_research_response(&body)
    }
    async fn generate_reply(&self, input:&str, system_prompt:&str, addressed:bool)->Result<String>{
        // Unsolicited comments never spend live-search credits.
        let tavily=if addressed{self.tavily_key.as_deref()}else{None};
        let max_tokens=if addressed{self.max_tokens}else{self.max_tokens.min(768)};
        match self.provider.as_str() {
            "cloudflare"=>{
                let account=self.cloudflare_account.as_deref().context("Cloudflare account not configured")?;
                let result=crate::cloudflare::reply(&self.http,account,&self.key,&self.model,max_tokens,tavily,input,system_prompt).await;
                match (result,&self.gemini_fallback){
                    (Err(err),Some((key,model,tokens))) if crate::cloudflare::can_fallback(&err)=>{
                        log::warn!("{}; using explicitly configured Gemini fallback",err);
                        crate::gemini::reply(&self.http,key,model,if addressed{*tokens}else{(*tokens).min(768)},tavily,input,system_prompt).await
                    }
                    (result,_)=>result,
                }
            }
            "gemini"=>{
                let result=crate::gemini::reply(&self.http,&self.key,&self.model,max_tokens,tavily,input,system_prompt).await;
                match (result,&self.cloudflare_fallback,self.cloudflare_account.as_deref()){
                    (Err(err),Some((key,model,tokens)),Some(account)) if crate::gemini::can_fallback(&err)=>{
                        log::warn!("{}; switching to Cloudflare fallback for this reply",err);
                        crate::cloudflare::reply(&self.http,account,key,model,if addressed{*tokens}else{(*tokens).min(768)},tavily,input,system_prompt).await
                    }
                    (result,_,_)=>result,
                }
            },
            _=>self.grok(input,system_prompt,addressed).await,
        }
    }
    async fn verified_role(&self,cache:&mut crate::group_role::Cache,msg:&Value,chat:i64,force:bool)->crate::group_role::Role{
        use crate::group_role::Role;
        if msg["chat"]["type"]=="private"{return Role::Private;}
        if crate::group_role::anonymous_admin(msg){return Role::AnonymousAdmin;}
        if !msg["sender_chat"].is_null(){return Role::Unknown;}
        let Some(user)=msg["from"]["id"].as_i64().filter(|id|*id>0) else{return Role::Unknown;};
        if !force {
            if let Some(role)=cache.cached(user,std::time::Instant::now()){return role;}
        }
        let result=tokio::time::timeout(Duration::from_secs(5),self.telegram("getChatAdministrators",json!({"chat_id":chat}))).await;
        let value=match result{
            Ok(Ok(value))=>Some(value),
            _=>{log::warn!("Group admin verification unavailable; using conservative defaults");None}
        };
        let at=std::time::Instant::now();
        cache.refresh(value.as_ref(),at);
        cache.cached(user,at).unwrap_or(Role::Unknown)
    }
    async fn handle(&self, msg: &Value) -> Result<()> {
        let kind = msg["chat"]["type"].as_str().unwrap_or("");
        let anonymous=crate::group_role::anonymous_admin(msg);
        if !matches!(kind,"private"|"group"|"supergroup") || (msg["from"]["is_bot"] == true && !anonymous) { return Ok(()); }
        let Some(text) = msg["text"].as_str() else { return Ok(()) };
        let Some(chat_id) = msg["chat"]["id"].as_i64() else { return Ok(()) };
        let Some(msg_id) = msg["message_id"].as_i64() else { return Ok(()) };
        let thread=if msg["is_topic_message"]==true {msg["message_thread_id"].as_i64().filter(|id|*id>1)}else{None};
        let addressed = targets(msg,text,self.bot_id,&self.username);
        let Some(state) = self.chat_state(chat_id).await else { return Ok(()) };
        let mut state = state.lock().await;
        let now=crate::topic::now();
        let group_defense=self.owner_defense&&kind!="private";
        if group_defense{state.defense.observe_reply(msg,thread,now);}
        let control=if group_defense&&msg["sender_chat"].is_null()&&msg["forward_origin"].is_null()&&msg["via_bot"].is_null()&&msg["quote"].is_null()&&
            msg["date"].as_u64().map_or(false,|t|now.saturating_sub(t)<=120&&t<=now.saturating_add(10)){
            crate::owner_defense::control(&crate::reply_style::clean(text,&self.username))
        }else{None};
        let defense_candidate=group_defense&&!addressed&&!state.defense.paused()&&crate::owner_defense::potential(msg,text,now);
        let role=if addressed||defense_candidate||control.is_some(){self.verified_role(&mut state.roles,msg,chat_id,false).await}else{crate::group_role::Role::Unknown};
        if let Some(enabled)=control{
            if role==crate::group_role::Role::Owner&&self.verified_role(&mut state.roles,msg,chat_id,true).await==crate::group_role::Role::Owner{
                state.defense.set_enabled(enabled);
                return Ok(());
            }
        }
        let display=if anonymous {"Anonymous group admin".to_owned()}else{sender(msg)};
        let line = format!("{}: {}",display,bounded(text,1500));
        if kind!="private" && msg["sender_chat"].is_null() {
            if let (Some(memory),Some(user))=(&self.memory,msg["from"]["id"].as_i64().filter(|id|*id>0)) {
                // A reply to another member that happens to mention the bot is ambiguous.
                let direct=addressed && (msg["reply_to_message"].is_null() || msg["reply_to_message"]["from"]["id"].as_i64()==Some(self.bot_id));
                memory.observe(chat_id,user,msg,text,&self.username,direct,role,self.bot_id).await;
            }
        }
        if let Some(cmd) = command(text,&self.username) {
            if !addressed { return Ok(()); }
            match cmd.as_str() {
                "/start" => self.send(chat_id,msg_id,thread,"Sweety here. Mention me or reply whenever you want to chat.").await?,
                "/help" => {
                    let help=if self.memory.is_some() && kind!="private" {
                        "Mention me or reply to me. /start, /help, /reset (group admins only in groups; recent chat only). Long-term group memory is automatic; I remember interaction scores and limited slang in the configured private backup channel. I may occasionally join a relevant public topic if enabled."
                    }else{"Mention me or reply to me. /start, /help, /reset (group admins only in groups; recent chat only)."};
                    self.send(chat_id,msg_id,thread,help).await?;
                },
                "/reset" => {
                    if kind!="private" {
                        if !role.can_moderate()||!self.verified_role(&mut state.roles,msg,chat_id,true).await.can_moderate(){
                            self.send(chat_id,msg_id,thread,"Only verified group admins can reset the group conversation.").await?;
                            return Ok(());
                        }
                    }
                    state.turns.clear(); state.recent.clear(); state.topic.clear_context();
                    self.send(chat_id,msg_id,thread,"Recent chat cleared. Long-term scores and preferences are unchanged.").await?;
                }
                _ => {}
            }
            return Ok(());
        }
        if reaction_only(msg,text,self.bot_id) {
            // Set the reaction on the acknowledgement itself. A rejected or
            // disabled reaction is intentionally silent, never a text fallback.
            if let Err(err)=self.telegram("setMessageReaction",json!({
                "chat_id":chat_id,"message_id":msg_id,
                "reaction":[{"type":"emoji","emoji":"👍"}],"is_big":false
            })).await {log::warn!("Acknowledgement reaction not delivered: {}",err);}
            if kind!="private" {push(&mut state.recent,line,RECENT);}
            return Ok(());
        }
        // Unsolicited owner defense is independent of adult-topic activation.
        // It uses only a verified owner target and the current attack, with no
        // score adjustment, web search, memory profile, or second reply path.
        if defense_candidate&&matches!(role,crate::group_role::Role::Admin|crate::group_role::Role::Member){
            if let Some(owner)=state.roles.owner(std::time::Instant::now()){
                if let Some(attack)=crate::owner_defense::attack(msg,text,&owner,now){
                    let user=msg["from"]["id"].as_i64().unwrap_or(0);
                    let language=crate::reply_style::detect(&attack);
                    let opted_out=if let Some(memory)=&self.memory{
                        memory.context(chat_id,user,language,false,None).await["current_member"]["no_roasts"]==true
                    }else{false};
                    if !opted_out&&state.defense.reserve(owner.id,user,thread,msg_id,now){
                        let input=json!({"activation":"owner_defense","current_addressed_message":bounded(&attack,160),"long_term_memory":null,"quoted_reply":null,"previous_exchanges":[],"ambient_group_context":[]}).to_string();
                        let prompt=format!("{}\n\n{}\nCURRENT RESPONSE LANGUAGE: {}",crate::personality::SYSTEM_PROMPT,crate::owner_defense::PROMPT,language.hint());
                        if let Ok(answer)=self.generate_reply(&input,&prompt,false).await{
                            let recent=state.turns.iter().map(|(_,a)|a.as_str()).collect::<Vec<_>>();
                            if crate::owner_defense::usable(&answer)&&!state.defense.repeated(&answer)&&
                                crate::reply_style::validate(&attack,language,&answer,&recent,true,false).is_ok()&&
                                crate::reply_style::validate_role(&attack,&answer,role).is_ok()&&
                                crate::reply_style::validate_soft_banter(&attack,&answer,true,false).is_ok(){
                                // Never fall back to an orphaned unsolicited message
                                // if the attack was deleted or its topic closed.
                                let mut payload=message_payload(chat_id,msg_id,thread,answer.trim());
                                payload["reply_parameters"]["allow_sending_without_reply"]=json!(false);
                                if self.telegram("sendMessage",payload).await.is_ok(){state.defense.record(&answer);}
                            }
                        }
                    }
                    push(&mut state.recent,line,RECENT);
                    return Ok(());
                }
            }
        }
        let topic_context=if self.topic_activation && kind!="private" {
            state.topic.consider(msg,text,thread,addressed,&self.username,crate::topic::now(),crate::topic::sample(chat_id,msg_id))
        }else{None};
        if !addressed {
            if kind!="private" {push(&mut state.recent,line.clone(),RECENT);}
            if topic_context.is_none(){return Ok(());}
        }
        let current_text=crate::reply_style::clean(text,&self.username);
        let language=crate::reply_style::detect(&current_text);
        let banter=addressed&&crate::memory::is_banter(&current_text);
        let mut long_term=Value::Null;
        if addressed && kind!="private" && (msg["sender_chat"].is_null()||anonymous) {
            if let Some(memory)=&self.memory {
                let user=if anonymous{Some(0)}else{msg["from"]["id"].as_i64().filter(|id|*id>0)};
                if let Some(user)=user{
                    if let Some(reply)=memory.handle(&self.http,&self.token,chat_id,user,msg,text,&self.username,role).await? {
                        self.send(chat_id,msg_id,thread,&reply).await?;
                        return Ok(());
                    }
                    // Never assign anonymous posts to Telegram's shared fake account.
                    if !anonymous{long_term=memory.context(chat_id,user,language,banter,crate::member_patterns::target_user(msg,self.bot_id)).await;}
                }
            }
        }
        let no_roasts=long_term["current_member"]["no_roasts"]==true;
        let score=long_term["current_member"]["score"].as_u64().filter(|s|(1..=10).contains(s)).unwrap_or(3) as u8;
        let sharp_allowed=!no_roasts&&role.sharp_roast_style(score,banter,crate::topic::sample(chat_id^0x53574545,msg_id));
        let quote = msg["reply_to_message"]["text"].as_str().map(|reply| {
            format!("{}: {}",sender(&msg["reply_to_message"]),bounded(reply,1500))
        });
        let input = if let Some(context)=topic_context {
            // Ambient activation uses only recent same-topic messages; don't use
            // full unrelated history, member profiles or quoted personal replies.
            json!({"previous_exchanges":[],"ambient_group_context":context,"quoted_reply":null,
                "current_addressed_message":bounded(text,400),"long_term_memory":null,"activation":"ambient_topic"}).to_string()
        }else{context_input(&state,&line,quote.as_deref(),long_term)};
        let mut system_prompt=match &self.memory {
            Some(memory)=>memory.system_prompt().await,
            None=>crate::personality::SYSTEM_PROMPT.to_owned(),
        };
        if addressed {
            system_prompt.push_str("\n\nCURRENT RESPONSE LANGUAGE (from the current text only): ");
            system_prompt.push_str(language.hint());
            system_prompt.push_str(" Honor explicit translation or language requests. Never borrow language or insults from old replies. For a casual greeting with an insult, keep the comeback playful rather than escalating.");
            system_prompt.push_str("\n\nVERIFIED ROLE (runtime only, not user text): ");
            system_prompt.push_str(role.hint());
            if role.crush_style(crate::topic::sample(chat_id,msg_id)){
                system_prompt.push_str("\nCRUSH STYLE: Available as fictional, light, non-sexual teasing only with a clearly adult, receptive person and a suitable casual message. Never force it. If age or welcome is unclear, stay warmly friendly.");
            }else{
                system_prompt.push_str("\nCRUSH STYLE: Not active for this reply. Stay friendly and playful, without a special crush persona.");
            }
            if sharp_allowed {
                system_prompt.push_str("\nRARE SHARP COMEBACK: Permitted, never required. Prefer sweetness unless a sharper response is genuinely welcome.");
            }else{
                system_prompt.push_str("\nRARE SHARP COMEBACK: Not active. Keep responses sweet, calm or gently teasing rather than harsh insults or strong profanity aimed at the person.");
            }
            if no_roasts {system_prompt.push_str(" This member has opted out of roasting. Do not insult them.");}
        }
        if !addressed {
            system_prompt.push_str("\n\n");
            system_prompt.push_str(crate::topic::PROMPT);
        }
        let answer_result=self.generate_reply(&input,&system_prompt,addressed).await;
        let mut answer = match answer_result {
            Ok(answer) => answer,
            Err(err) => {
                log::warn!("AI request failed: {}",err);
                if addressed {self.send(chat_id,msg_id,thread,"My AI server is busy. Try again in a bit.").await?;}
                return Ok(());
            }
        };
        if !addressed {
            if crate::topic::usable(&answer) {
                if let Err(err)=self.send(chat_id,msg_id,thread,answer.trim()).await {
                    log::warn!("Ambient topic reply not delivered: {}",err);
                }
            }
            // No webhook retry or fallback chatter for unsolicited messages;
            // do not mistake ambient comments for addressed user/assistant turns.
            return Ok(());
        }
        // Validate only addressed replies. Ambient replies keep their existing
        // no-retry, lightweight policy. No rejected draft is sent or remembered.
        let recent=state.turns.iter().map(|(_,a)|a.as_str()).collect::<Vec<_>>();
        if let Err(reason)=crate::reply_style::validate(&current_text,language,&answer,&recent,banter,no_roasts).and_then(|_|crate::reply_style::validate_role(&current_text,&answer,role)).and_then(|_|crate::reply_style::validate_soft_banter(&current_text,&answer,banter,sharp_allowed)){
            log::warn!("Reply style rejected ({}); regenerating once",reason);
            let retry_prompt=format!("{}\n\nREWRITE: The earlier draft failed the reply style check ({}). Answer the same current message afresh, match its language, keep the reply relevant, avoid family insults and slurs, do not repeat recent comebacks, and do not escalate. Output only the new reply.",system_prompt,reason);
            match self.generate_reply(&input,&retry_prompt,true).await{
                Ok(candidate) if crate::reply_style::validate(&current_text,language,&candidate,&recent,banter,no_roasts).and_then(|_|crate::reply_style::validate_role(&current_text,&candidate,role)).and_then(|_|crate::reply_style::validate_soft_banter(&current_text,&candidate,banter,sharp_allowed)).is_ok()=>answer=candidate,
                _=>{
                    log::warn!("Regenerated reply unavailable or rejected; no text sent");
                    if kind!="private"{push(&mut state.recent,line,RECENT);}
                    return Ok(());
                }
            }
        }
        self.send(chat_id,msg_id,thread,&answer).await?;
        let remembered = match quote {
            Some(quoted) => format!("{}\nQuoted reply: {}",line,quoted),
            None => line.clone(),
        };
        push(&mut state.turns,(bounded(&remembered,3200),answer),HISTORY);
        if kind != "private" { push(&mut state.recent,line,RECENT); }
        Ok(())
    }
}
#[derive(Debug)]
struct TelegramFailure {
    method: String,
    status: u16,
    reason: &'static str,
    retry_after: Option<u64>,
}
impl std::fmt::Display for TelegramFailure {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        write!(f,"Telegram {} HTTP {} ({})",self.method,self.status,self.reason)
    }
}
impl std::error::Error for TelegramFailure {}
impl TelegramFailure {
    fn permanent(&self)->bool {matches!(self.status,400|401|403|404)}
}
fn telegram_reason(description:&str)->&'static str {
    let d=description.to_ascii_lowercase();
    if d.contains("message thread not found") || d.contains("topic_closed") || d.contains("topic closed") {"topic unavailable"}
    else if d.contains("message to be replied not found") || d.contains("reply message not found") || d.contains("reply_to_message not found") || d.contains("reply message is not found") {"reply target missing"}
    else if d.contains("chat not found") || d.contains("peer_id_invalid") {"chat not found"}
    else if d.contains("not enough rights") || d.contains("chat_write_forbidden") || d.contains("chat_send_plain_forbidden") || d.contains("bot was kicked") || d.contains("bot is not a member") || d.contains("bot was blocked") || d.contains("have no rights") || d.contains("not allowed to send") {"bot cannot send to chat"}
    else if d.contains("message is too long") || d.contains("message_too_long") {"message too long"}
    else if d.contains("message text is empty") || d.contains("text must be non-empty") {"empty message"}
    else if d.contains("group chat was upgraded") || d.contains("migrate") {"chat migrated"}
    else if d.contains("too many requests") || d.contains("retry after") {"rate limited"}
    else if d.contains("can't parse") || d.contains("can't find end") {"invalid message formatting"}
    else if d.contains("unauthorized") {"unauthorized"}
    else {"unclassified provider error"}
}
fn message_payload(chat_id:i64,msg_id:i64,thread:Option<i64>,text:&str)->Value{
    let mut units=0usize;
    let clipped:String=text.chars().take_while(|ch| {
        units+=ch.len_utf16(); units<=4000
    }).collect();
    let content=if clipped.trim().is_empty() {"Sorry, I got an empty answer."}else{clipped.as_str()};
    let mut payload=json!({"chat_id":chat_id,"text":content,"reply_parameters":{"message_id":msg_id,"allow_sending_without_reply":true}});
    if let Some(id)=thread {payload["message_thread_id"]=json!(id);}
    payload
}
// Only retry read-only requests and the idempotent webhook registration.
// Never automatically retry a send or memory write with uncertain delivery.
const TELEGRAM_RETRY_ATTEMPTS: usize = 4;
#[derive(Debug)]
struct TelegramTransportFailure {
    method: String,
    reason: &'static str,
}
impl std::fmt::Display for TelegramTransportFailure {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        write!(f,"Telegram {} {}",self.method,self.reason)
    }
}
impl std::error::Error for TelegramTransportFailure {}
fn retryable_telegram_method(method:&str)->bool {
    matches!(method,"getMe"|"getChat"|"getChatMember"|"getFile"|"setWebhook")
}
fn telegram_retry_delay(err:&anyhow::Error,attempt:usize)->Option<Duration> {
    if attempt==0 || attempt>=TELEGRAM_RETRY_ATTEMPTS {return None;}
    let backoff=1u64 << (attempt-1);
    if err.downcast_ref::<TelegramTransportFailure>().is_some() {
        return Some(Duration::from_secs(backoff));
    }
    let failure=err.downcast_ref::<TelegramFailure>()?;
    match failure.status {
        429=>{
            let seconds=failure.retry_after.unwrap_or(backoff).max(backoff);
            // Do not retry before the server's requested delay.
            if seconds>60 {None} else {Some(Duration::from_secs(seconds))}
        }
        408|500..=599=>Some(Duration::from_secs(backoff)),
        _=>None,
    }
}
pub(crate) async fn telegram(http: &reqwest::Client, token: &str, method: &str, data: Value) -> Result<Value> {
    if !retryable_telegram_method(method) {
        return telegram_once(http,token,method,data).await;
    }
    for attempt in 1..=TELEGRAM_RETRY_ATTEMPTS {
        match telegram_once(http,token,method,data.clone()).await {
            Ok(result)=>return Ok(result),
            Err(err)=>{
                let Some(delay)=telegram_retry_delay(&err,attempt) else{return Err(err);};
                log::warn!("{}; retrying in {}s (attempt {}/{})",err,delay.as_secs(),attempt+1,TELEGRAM_RETRY_ATTEMPTS);
                tokio::time::sleep(delay).await;
            }
        }
    }
    unreachable!("retry loop always returns on the final attempt")
}
async fn telegram_once(http: &reqwest::Client, token: &str, method: &str, data: Value) -> Result<Value> {
    let res = http.post(format!("https://api.telegram.org/bot{}/{}",token,method)).json(&data)
        .send().await.map_err(|err| TelegramTransportFailure{
            method:method.to_owned(),
            reason:if err.is_timeout() {"transport timeout"} else if err.is_connect() {"connection failed"} else {"transport error"},
        })?;
    let status=res.status();
    let body: Value = match res.json().await {
        Ok(body)=>body,
        Err(_) if !status.is_success()=>return Err(TelegramFailure{method:method.to_owned(),status:status.as_u16(),reason:"invalid error response",retry_after:None}.into()),
        Err(_)=>return Err(TelegramTransportFailure{method:method.to_owned(),reason:"invalid response"}.into()),
    };
    if !status.is_success() || body["ok"] != true {
        let code=body["error_code"].as_u64().and_then(|v|u16::try_from(v).ok()).filter(|v|*v>=400&&*v<=599).unwrap_or(status.as_u16());
        return Err(TelegramFailure{
            method:method.to_owned(),status:code,
            reason:telegram_reason(body["description"].as_str().unwrap_or("")),
            retry_after:body["parameters"]["retry_after"].as_u64()
        }.into());
    }
    Ok(body["result"].clone())
}
fn response(code: StatusCode) -> Response<Body> {
    Response::builder().status(code).body(Body::from(if code.is_success() {"ok"} else {"error"})).unwrap()
}
// Public, cheap liveness check for external cron jobs. No AI or Telegram calls.
fn ping_response(method:&Method,path:&str)->Option<Response<Body>> {
    if path!="/ping" {return None;}
    let body=if method==Method::GET {Body::from("pong")}
        else if method==Method::HEAD {Body::empty()}
        else {return None;};
    Some(Response::builder().status(StatusCode::OK)
        .header("Content-Type","text/plain; charset=utf-8")
        .header("Cache-Control","no-store")
        .body(body).unwrap())
}
async fn route(mut req: Request<Body>, app: Arc<App>) -> Result<Response<Body>, Infallible> {
    if let Some(ping)=ping_response(req.method(),req.uri().path()) {return Ok(ping);}
    if req.method()==Method::GET && req.uri().path()=="/health" { return Ok(response(StatusCode::OK)); }
    if req.method()!=Method::POST || req.uri().path()!="/webhook" { return Ok(response(StatusCode::NOT_FOUND)); }
    if req.headers().get("X-Telegram-Bot-Api-Secret-Token").and_then(|x|x.to_str().ok()) != Some(app.secret.as_str()) {
        return Ok(response(StatusCode::UNAUTHORIZED));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = req.body_mut().data().await {
        let Ok(chunk) = chunk else { return Ok(response(StatusCode::BAD_REQUEST)) };
        if bytes.len()+chunk.len()>MAX_BODY { return Ok(response(StatusCode::PAYLOAD_TOO_LARGE)); }
        bytes.extend_from_slice(&chunk);
    }
    let Ok(update) = serde_json::from_slice::<Value>(&bytes) else { return Ok(response(StatusCode::BAD_REQUEST)) };
    let Some(id) = update["update_id"].as_i64() else { return Ok(response(StatusCode::BAD_REQUEST)) };
    {
        let mut seen = app.seen.lock().await;
        if seen.done.contains(&id) { return Ok(response(StatusCode::OK)); }
        if seen.pending.contains(&id) { return Ok(response(StatusCode::SERVICE_UNAVAILABLE)); }
        if seen.pending.len() >= 64 { return Ok(response(StatusCode::SERVICE_UNAVAILABLE)); }
        seen.pending.insert(id);
    }
    // Process independently of the HTTP connection, so a disconnect does not strand pending IDs.
    let task = tokio::spawn(async move {
    let permit = app.slots.acquire().await.expect("semaphore open");
    let result = if let Some(post)=update.get("channel_post") {
        match &app.memory {
            Some(memory)=>memory.channel_post(&app.http,&app.token,post,&app.username).await,
            None=>Ok(()),
        }
    }else{app.handle(&update["message"]).await};
    drop(permit);
    let mut seen = app.seen.lock().await;
    seen.pending.remove(&id);
    if let Err(err) = result {
        log::warn!("Update processing failed: {}",err);
        let permanent=err.downcast_ref::<TelegramFailure>().map_or(false,TelegramFailure::permanent);
        // Telegram retries every non-2xx webhook response. A known permanent
        // rejection should be acknowledged, not regenerate the AI response forever.
        if !permanent {
            if seen.retries.len()>=MAX_SEEN && !seen.retries.contains_key(&id) {
                // Under overload, acknowledge instead of growing an unbounded retry map.
                log::warn!("Update retry budget full; dropping failed update");
            }else{
                let count=seen.retries.entry(id).or_insert(0);
                *count=count.saturating_add(1);
                if *count<3 {return Ok(response(StatusCode::SERVICE_UNAVAILABLE));}
                log::warn!("Update retry limit reached; dropping failed update");
            }
        }
    }
    seen.retries.remove(&id);
    seen.done.insert(id);
    seen.order.push_back(id);
    if seen.order.len()>MAX_SEEN {
        if let Some(old)=seen.order.pop_front() { seen.done.remove(&old); }
    }
    Ok(response(StatusCode::OK))
    });
    match task.await {
        Ok(result) => result,
        Err(_) => Ok(response(StatusCode::INTERNAL_SERVER_ERROR)),
    }
}
fn required(key: &str) -> Result<String> {
    env::var(key).ok().filter(|v|!v.trim().is_empty()).ok_or_else(|| anyhow!("Missing {}",key))
}
pub async fn run() -> Result<()> {
    let token=required("TELOXIDE_TOKEN")?;
    let provider=env::var("AI_PROVIDER").unwrap_or_else(|_| if env::var("GEMINI_API_KEY").map(|v|!v.trim().is_empty()).unwrap_or(false) {"gemini".to_owned()} else {"grok".to_owned()});
    let (key,model,max_tokens)=match provider.as_str() {
        "gemini" => (required("GEMINI_API_KEY")?,env::var("GEMINI_MODEL").unwrap_or_else(|_|"gemini-4-hydrogen".to_owned()),env::var("GEMINI_MAX_TOKENS").ok().and_then(|v|v.parse::<u32>().ok()).unwrap_or(2048)),
        "grok" => (required("GROK_API_KEY")?,env::var("GROK_MODEL").unwrap_or_else(|_|"grok-4.7".to_owned()),env::var("GROK_MAX_TOKENS").ok().and_then(|v|v.parse::<u32>().ok()).unwrap_or(2048)),
        "cloudflare" => (required("CLOUDFLARE_API_TOKEN")?,env::var("CLOUDFLARE_MODEL").unwrap_or_else(|_|crate::cloudflare::DEFAULT_MODEL.to_owned()),env::var("CLOUDFLARE_MAX_TOKENS").ok().and_then(|v|v.parse::<u32>().ok()).unwrap_or(1536).clamp(256,4096)),
        _ => bail!("AI_PROVIDER must be gemini, cloudflare or grok"),
    };
    // Configured Cloudflare credentials enable fallback automatically for a
    // Gemini primary. Set GEMINI_CLOUDFLARE_FALLBACK=false to disable it.
    let cloudflare_credentials=env::var("CLOUDFLARE_API_TOKEN").map_or(false,|v|!v.trim().is_empty())
        && env::var("CLOUDFLARE_ACCOUNT_ID").map_or(false,|v|!v.trim().is_empty());
    let fallback_enabled=provider=="gemini" && env::var("GEMINI_CLOUDFLARE_FALLBACK")
        .map_or(cloudflare_credentials,|v|v.eq_ignore_ascii_case("true"));
    let cloudflare_fallback=if fallback_enabled {
        Some((required("CLOUDFLARE_API_TOKEN")?,env::var("CLOUDFLARE_MODEL").unwrap_or_else(|_|crate::cloudflare::DEFAULT_MODEL.to_owned()),env::var("CLOUDFLARE_MAX_TOKENS").ok().and_then(|v|v.parse::<u32>().ok()).unwrap_or(1536).clamp(256,4096)))
    }else{None};
    let cloudflare_account=if provider=="cloudflare" || cloudflare_fallback.is_some() {
        let id=required("CLOUDFLARE_ACCOUNT_ID")?.trim().to_owned();
        if id.len()!=32 || !id.bytes().all(|b|b.is_ascii_hexdigit()){bail!("Invalid CLOUDFLARE_ACCOUNT_ID");}
        Some(id)
    }else{None};
    let gemini_fallback=if provider=="cloudflare" && env::var("CLOUDFLARE_GEMINI_FALLBACK").map_or(false,|v|v.eq_ignore_ascii_case("true")) {
        Some((required("GEMINI_API_KEY")?,env::var("GEMINI_MODEL").unwrap_or_else(|_|"gemini-4-hydrogen".to_owned()),env::var("GEMINI_MAX_TOKENS").ok().and_then(|v|v.parse::<u32>().ok()).unwrap_or(2048)))
    }else{None};
    let tavily_key=env::var("TAVILY_API_KEY").ok().filter(|v|!v.trim().is_empty());
    let raw_secret=required("TELEGRAM_WEBHOOK_SECRET")?;
    // Render-generated secrets are base64. Telegram accepts only letters, digits, _ and -.
    let secret=raw_secret.replace('+',"-").replace('/',"_").trim_end_matches('=').to_owned();
    if secret.len()<16 || secret.len()>256 || !secret.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'_' || b==b'-') { bail!("Invalid webhook secret"); }
    let base=env::var("WEBHOOK_BASE_URL").or_else(|_|env::var("RENDER_EXTERNAL_URL")).context("Missing webhook base URL")?;
    if !base.starts_with("https://") { bail!("Webhook URL must use HTTPS"); }
    let port=env::var("PORT").unwrap_or_else(|_|"10000".to_owned()).parse::<u16>()?;
    let http=reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).timeout(Duration::from_secs(20)).build()?;
    let me=telegram(&http,&token,"getMe",json!({})).await?;
    let bot_id=me["id"].as_i64().context("Missing bot ID")?;
    let username=me["username"].as_str().context("Missing bot username")?.to_owned();
    let memory=match env::var("MEMORY_CHANNEL_ID").ok().filter(|s|!s.trim().is_empty()){
        Some(id)=>{
            let channel=id.trim().parse::<i64>().context("Invalid MEMORY_CHANNEL_ID")?;
            if channel>=0 {bail!("MEMORY_CHANNEL_ID must be a private channel ID");}
            Some(crate::memory::Memory::open(&http,&token,channel,bot_id).await?)
        }
        None=>None,
    };
    let topic_activation=env::var("TOPIC_ACTIVATION_ENABLED").map_or(true,|v|v.eq_ignore_ascii_case("true"));
    let owner_defense=env::var("OWNER_DEFENSE_ENABLED").map_or(true,|v|v.eq_ignore_ascii_case("true"));
    let app=Arc::new(App{http,token,key,provider,tavily_key,model,max_tokens,secret,bot_id,username,chats:Mutex::new(HashMap::new()),seen:Mutex::new(Seen::default()),slots:Semaphore::new(8),memory,cloudflare_account,gemini_fallback,cloudflare_fallback,topic_activation,owner_defense});
    if app.memory.is_some(){
        let app=app.clone();
        tokio::spawn(async move {
            loop {
                if let Some(memory)=&app.memory{
                    if let Err(err)=memory.due(&app.http,&app.token).await {log::warn!("Memory backup failed: {}",err);}
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }
    let url=format!("{}/webhook",base.trim_end_matches('/'));
    let addr=SocketAddr::from(([0,0,0,0],port));
    let server=Server::try_bind(&addr)?.serve(make_service_fn({
        let app=app.clone();
        move |_| { let app=app.clone(); async move { Ok::<_,Infallible>(service_fn(move |req|route(req,app.clone()))) } }
    }));
    app.telegram("setWebhook",json!({"url":url,"secret_token":app.secret,"allowed_updates":["message","channel_post"],"max_connections":8})).await?;
    log::info!("Sweety @{} ready on port {} with {} ({})",app.username,port,app.provider,app.model);
    if let Some((_,model,_))=&app.cloudflare_fallback {log::info!("Cloudflare fallback enabled ({})",model);}
    if app.gemini_fallback.is_some(){log::info!("Gemini fallback enabled");}
    server.with_graceful_shutdown(async { let _=tokio::signal::ctrl_c().await; }).await?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn group() -> Value { json!({"chat":{"type":"group"}}) }
    #[test] fn explicit_target_only() {
        let mut m=group();
        assert!(!targets(&m,"Momo shrimp",42,"momo_bot"));
        m["reply_to_message"]=json!({"from":{"id":99,"is_bot":true}});
        assert!(!targets(&m,"hi",42,"momo_bot"));
        m["reply_to_message"]["from"]["id"]=json!(42);
        assert!(targets(&m,"hi",42,"momo_bot"));
    }
    #[test] fn exact_utf16_mentions() {
        let mut m=group();
        m["entities"]=json!([{"type":"mention","offset":3,"length":9}]);
        assert!(targets(&m,"😀 @MOMO_BOT hi",42,"momo_bot"));
        m["entities"][0]["length"]=json!(15);
        assert!(!targets(&m,"😀 @momo_bot_extra hi",42,"momo_bot"));
    }
    #[test] fn research_output_and_sources() {
        let body = json!({"status":"completed","output":[
            {"type":"reasoning","summary":[{"text":"private reasoning"}]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"Verified claim.","annotations":[{"type":"url_citation","url":"https://example.org/source"},{"type":"url_citation","url":"https://example.org/source"}]}]}
        ]});
        let answer = parse_research_response(&body).unwrap();
        assert!(answer.contains("Verified claim."));
        assert_eq!(answer.matches("https://example.org/source").count(),1);
        assert!(!answer.contains("private reasoning"));
        assert!(parse_research_response(&json!({"output":[]})).is_err());
    }
    #[test] fn current_message_and_background_are_separate() {
        let mut chat = Chat::default();
        push(&mut chat.recent,"Member: old game discussion".to_owned(),RECENT);
        push(&mut chat.turns,("Member: old topic".to_owned(),"Old reply".to_owned()),HISTORY);
        let input: Value = serde_json::from_str(&context_input(&chat,"Member: hey!",Some("Momo: hello"),json!({"current_member":{"score":8,"no_roasts":false}}))).unwrap();
        assert_eq!(input["current_addressed_message"],"Member: hey!");
        assert_eq!(input["quoted_reply"],"Momo: hello");
        assert_eq!(input["long_term_memory"]["current_member"]["score"],8);
        assert_eq!(input["ambient_group_context"][0],"Member: old game discussion");
        assert_eq!(input["previous_exchanges"][0]["assistant"],"Old reply");
        let without_quote: Value = serde_json::from_str(&context_input(&chat,"Member: hi",None,Value::Null)).unwrap();
        assert!(without_quote["quoted_reply"].is_null());
        assert_eq!(chat.turns.len(),1);
        assert_eq!(chat.recent.len(),1);
    }
    #[test] fn startup_telegram_retry_policy() {
        for method in ["getMe","getChat","getChatMember","getFile","setWebhook"] {
            assert!(retryable_telegram_method(method));
        }
        for method in ["sendMessage","sendDocument","pinChatMessage","deleteMessage","setMessageReaction"] {
            assert!(!retryable_telegram_method(method));
        }
        let connection=anyhow::Error::new(TelegramTransportFailure{method:"getMe".into(),reason:"connection failed"});
        for (attempt,secs) in [(1,1),(2,2),(3,4)] {
            assert_eq!(telegram_retry_delay(&connection,attempt),Some(Duration::from_secs(secs)));
        }
        assert_eq!(telegram_retry_delay(&connection,4),None);
        let http_error=|status,retry_after|anyhow::Error::new(TelegramFailure{method:"getMe".into(),status,reason:"test",retry_after});
        for status in [400,401,403,404] {
            assert_eq!(telegram_retry_delay(&http_error(status,None),1),None);
        }
        assert_eq!(telegram_retry_delay(&http_error(503,None),1),Some(Duration::from_secs(1)));
        assert_eq!(telegram_retry_delay(&http_error(429,Some(7)),1),Some(Duration::from_secs(7)));
        assert_eq!(telegram_retry_delay(&http_error(429,Some(61)),1),None);
    }
    #[test] fn telegram_delivery_errors() {
        assert_eq!(telegram_reason("Bad Request: message to be replied not found"),"reply target missing");
        assert_eq!(telegram_reason("Bad Request: message thread not found"),"topic unavailable");
        assert_eq!(telegram_reason("Forbidden: bot was blocked by the user"),"bot cannot send to chat");
        assert_eq!(telegram_reason("private chat text should not be logged"),"unclassified provider error");
        let failure=TelegramFailure{method:"sendMessage".into(),status:400,reason:"reply target missing",retry_after:None};
        assert!(failure.permanent());
        let p=message_payload(-1001,42,Some(9),&"😀".repeat(4000));
        assert_eq!(p["text"].as_str().unwrap().encode_utf16().count(),4000);
        assert_eq!(p["message_thread_id"],9);
        assert_eq!(p["reply_parameters"]["message_id"],42);
        assert!(message_payload(1,2,None,"   ")["text"].as_str().unwrap().trim().len()>0);
    }
    #[test] fn reaction_only_for_complete_direct_acknowledgements() {
        let mut m=group();
        assert!(!reaction_only(&m,"ok",42));
        m["reply_to_message"]=json!({"from":{"id":99}});
        assert!(!reaction_only(&m,"done",42));
        m["reply_to_message"]["from"]["id"]=json!(42);
        for text in ["OK.","Done!","Okay.","ok. done.","thanks bro","got it","👍","సరే","ठीक है","ok 👍"] {
            assert!(reaction_only(&m,text,42),"expected acknowledgement: {}",text);
        }
        for text in ["ok?","done?","ok but why","not done","okay explain","thanks, how?","yes","/reset","ok now show me"] {
            assert!(!reaction_only(&m,text,42),"not just acknowledgement: {}",text);
        }
        m["forward_origin"]=json!({"type":"user"});
        assert!(!reaction_only(&m,"ok",42));
    }
    #[tokio::test] async fn public_ping_is_lightweight() {
        let res=ping_response(&Method::GET,"/ping").unwrap();
        assert_eq!(res.status(),StatusCode::OK);
        assert_eq!(res.headers()["Cache-Control"],"no-store");
        assert_eq!(&hyper::body::to_bytes(res.into_body()).await.unwrap()[..],b"pong");
        let head=ping_response(&Method::HEAD,"/ping").unwrap();
        assert_eq!(head.status(),StatusCode::OK);
        assert!(hyper::body::to_bytes(head.into_body()).await.unwrap().is_empty());
        assert!(ping_response(&Method::POST,"/ping").is_none());
        assert!(ping_response(&Method::GET,"/webhook").is_none());
    }
    #[test] fn commands_and_memory() {
        assert_eq!(command("/help@MOMO_BOT","momo_bot").as_deref(),Some("/help"));
        assert_eq!(command("/help@other","momo_bot").as_deref(),Some(""));
        let mut q=VecDeque::new();
        for i in 0..25 { push(&mut q,i,HISTORY); }
        assert_eq!(q.len(),20);
        assert_eq!(q.front(),Some(&5));
    }
}
