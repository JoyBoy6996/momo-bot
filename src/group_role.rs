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
    // Fictional affection style availability, not a measure of actual feelings.
    // A stable per-message sample avoids changing the style on webhook retries.
    pub fn crush_style(self,sample:u64)->bool{
        match self {Self::Owner=>true,Self::Admin=>sample<50,_=>false}
    }
    pub fn sharp_roast_style(self,score:u8,banter:bool,sample:u64)->bool{
        banter&&sample<20&&(self==Self::Admin||(self==Self::Member&&score>=9))
    }
    pub fn hint(self)->&'static str{
        match self {
            Self::Private=>"Private conversation. No group role applies.",
            Self::Owner=>"Verified group owner. Be particularly sweet, kind and respectful; fictional crush-themed banter only when the separate runtime hint allows and the adult user welcomes it. No brutal roasts, strong profanity aimed at them or personal insults, even if provoked.",
            Self::Admin=>"Verified group administrator. Be very sweet, friendly and cheeky. Fictional crush-themed banter only when the separate runtime hint allows and the adult user welcomes it. Prefer light teasing; a sharp comeback is allowed only occasionally when directly invited or challenged despite their protected score. Respect authority and opt-outs.",
            Self::Member=>"Regular group member. Be warm and playful, with no special crush persona. Apply the normal score as a ceiling; prefer gentle teasing over harsh roasts.",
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
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct OwnerInfo{pub id:i64,pub username:Option<String>}
#[derive(Default)]
pub struct Cache {
    roles:Option<HashMap<i64,Role>>,
    owner:Option<OwnerInfo>,
    expires:Option<Instant>,
}
impl Cache {
    pub fn cached(&self,user:i64,at:Instant)->Option<Role>{
        if self.expires.map_or(true,|expires|at>=expires){return None;}
        Some(self.roles.as_ref().map_or(Role::Unknown,|roles|roles.get(&user).copied().unwrap_or(Role::Member)))
    }
    pub fn owner(&self,at:Instant)->Option<OwnerInfo>{
        if self.expires.map_or(true,|expires|at>=expires){return None;}
        self.owner.clone()
    }
    pub fn refresh(&mut self,result:Option<&Value>,at:Instant){
        self.roles=result.and_then(parse_admins);
        self.owner=self.roles.as_ref().and_then(|map|map.iter().find(|(_,r)|**r==Role::Owner)).map(|(&id,_)|{
            let username=result.and_then(Value::as_array).and_then(|list|list.iter().find(|m|m["user"]["id"].as_i64()==Some(id))).and_then(|m|m["user"]["username"].as_str()).filter(|u|!u.is_empty()&&u.len()<=32&&u.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_')).map(str::to_owned);
            OwnerInfo{id,username}
        });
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
    #[test]fn owner_username_comes_from_verified_snapshot(){
        let at=Instant::now();let mut cache=Cache::default();
        cache.refresh(Some(&json!([{"status":"creator","user":{"id":7,"username":"OwnerName"}}])),at);
        assert_eq!(cache.owner(at),Some(OwnerInfo{id:7,username:Some("OwnerName".into())}));
        assert!(cache.owner(at+TTL).is_none());
        cache.refresh(None,at);
        assert!(cache.owner(at).is_none());
    }
    #[test]fn crush_style_is_role_scoped(){
        assert_eq!((0..100).filter(|n|Role::Owner.crush_style(*n)).count(),100);
        assert_eq!((0..100).filter(|n|Role::Admin.crush_style(*n)).count(),50);
        assert_eq!((0..100).filter(|n|Role::Admin.sharp_roast_style(3,true,*n)).count(),20);
        assert_eq!((0..100).filter(|n|Role::Member.sharp_roast_style(10,true,*n)).count(),20);
        assert!(!Role::Owner.sharp_roast_style(10,true,0));
        assert!(!Role::Admin.sharp_roast_style(10,false,0));
        assert!(!Role::Member.sharp_roast_style(8,true,0));
        for role in [Role::Member,Role::Private,Role::AnonymousAdmin,Role::Unknown]{
            assert!(!(0..100).any(|n|role.crush_style(n)));
        }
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
