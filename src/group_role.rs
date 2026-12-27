//! Group-scoped, Telegram-verified roles. Never persist roles or infer them from names.
use serde_json::Value;
use std::{collections::HashMap,time::{Duration,Instant}};
const TTL:Duration=Duration::from_secs(300);
const FAILURE_TTL:Duration=Duration::from_secs(30);
const MAX_ADMINS:usize=1024;
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Role {Private,Owner,Admin,Member,AnonymousAdmin,Unknown}
impl Role {
    pub fn can_moderate(self)->bool{matches!(self,Self::Owner|Self::Admin|Self::AnonymousAdmin)}
    pub fn score_mutable(self)->bool{self==Self::Member}
    pub fn gentle_only(self)->bool{matches!(self,Self::Owner|Self::AnonymousAdmin|Self::Unknown)}
    pub fn hint(self)->&'static str{
        match self {
            Self::Private=>"Private conversation. No group role applies.",
            Self::Owner=>"Verified group owner. Show highest respect. Light friendly teasing is fine if welcome, but no brutal roasts, strong profanity aimed at them or personal insults even if provoked.",
            Self::Admin=>"Verified group administrator. Respect their authority and legitimate moderation requests. If they initiate direct banter or curse at you, a brutal profane comeback is allowed regardless of their protected stored score; never force a roast, and respect opt-outs. Normal conversation remains respectful.",
            Self::Member=>"Regular group member. Apply the normal behavior score and roasting rules.",
            Self::AnonymousAdmin=>"Verified anonymous group administrator, possibly the owner. Respect their moderation authority; use gentle teasing only, never brutal roasts or strong profanity aimed at them.",
            Self::Unknown=>"Group role could not be verified. Do not grant administrative authority, speculate about their status, or use harsh personal roasts. Keep any teasing gentle.",
        }
    }
}
// Telegram supplies sender_chat for posts made on behalf of the group.
// A linked/external channel or a display name cannot confer admin authority.
pub fn anonymous_admin(msg:&Value)->bool{
    matches!(msg["chat"]["type"].as_str(),Some("group"|"supergroup")) &&
    matches!(msg["sender_chat"]["type"].as_str(),Some("group"|"supergroup")) &&
    msg["chat"]["id"].as_i64().filter(|id|*id<0).is_some() &&
    msg["sender_chat"]["id"].as_i64()==msg["chat"]["id"].as_i64()
}
fn parse_admins(value:&Value)->Option<HashMap<i64,Role>>{
    let list=value.as_array()?;
    if list.is_empty()||list.len()>MAX_ADMINS{return None;}
    let mut map=HashMap::new();
    let mut owners=0;
    for member in list{
        let id=member["user"]["id"].as_i64().filter(|id|*id>0)?;
        let role=match member["status"].as_str()?{
            "creator"=>{owners+=1;Role::Owner},
            "administrator"=>Role::Admin,
            _=>return None,
        };
        if map.insert(id,role).is_some(){return None;}
    }
    // Missing owner or malformed data must not misclassify someone as a member.
    if owners!=1{return None;}
    Some(map)
}
#[derive(Default)]
pub struct Cache {
    roles:Option<HashMap<i64,Role>>,
    expires:Option<Instant>,
}
impl Cache {
    pub fn cached(&self,user:i64,at:Instant)->Option<Role>{
        if self.expires.map_or(true,|expires|at>=expires){return None;}
        Some(self.roles.as_ref().map_or(Role::Unknown,|roles|roles.get(&user).copied().unwrap_or(Role::Member)))
    }
    pub fn refresh(&mut self,result:Option<&Value>,at:Instant){
        self.roles=result.and_then(parse_admins);
        self.expires=Some(at+if self.roles.is_some(){TTL}else{FAILURE_TTL});
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn admins(owner:i64,admins:&[i64])->Value{
        let mut members=vec![json!({"status":"creator","user":{"id":owner}})];
        members.extend(admins.iter().map(|u|json!({"status":"administrator","user":{"id":u}})));
        json!(members)
    }
    #[test]fn cache_roles_expiry_promotion_demotion_and_failure(){
        let at=Instant::now();let mut a=Cache::default();let mut b=Cache::default();
        assert_eq!(a.cached(1,at),None);
        a.refresh(Some(&admins(1,&[2])),at);
        b.refresh(Some(&admins(9,&[])),at);
        assert_eq!(a.cached(1,at),Some(Role::Owner));assert_eq!(a.cached(2,at),Some(Role::Admin));
        assert_eq!(a.cached(3,at),Some(Role::Member));assert_eq!(b.cached(2,at),Some(Role::Member));
        assert_eq!(a.cached(2,at+TTL),None);
        a.refresh(Some(&admins(1,&[3])),at+TTL);
        assert_eq!(a.cached(2,at+TTL),Some(Role::Member));assert_eq!(a.cached(3,at+TTL),Some(Role::Admin));
        a.refresh(None,at+TTL);
        assert_eq!(a.cached(1,at+TTL),Some(Role::Unknown));
        assert_eq!(a.cached(1,at+TTL+FAILURE_TTL),None);
        a.refresh(Some(&json!([{"status":"administrator","user":{"id":2}}])),at+TTL);
        assert_eq!(a.cached(2,at+TTL),Some(Role::Unknown));
    }
    #[test]fn anonymous_and_fake_admins(){
        let mut msg=json!({"chat":{"id":-100,"type":"supergroup"},"from":{"id":9,"first_name":"Owner","is_bot":true},"sender_chat":{"id":-100,"type":"supergroup"}});
        assert!(anonymous_admin(&msg));
        msg["sender_chat"]["id"]=json!(-101);assert!(!anonymous_admin(&msg));
        msg["sender_chat"]=Value::Null;assert!(!anonymous_admin(&msg));
        assert!(Role::Admin.can_moderate()&&!Role::Member.can_moderate()&&!Role::Unknown.can_moderate());
        assert!(Role::Owner.gentle_only()&&!Role::Admin.gentle_only());
        assert!(!Role::Admin.score_mutable()&&Role::Member.score_mutable());
    }
}
