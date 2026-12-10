use std::io::{self, BufRead};
use chrono::{TimeZone, Utc, Duration};
use quotra_core::{UsagePoint, compute, forecast_short, forecast_detail};
use serde_json::{Value,json};
fn main() {
 let now=Utc.timestamp_opt(1800000000,0).unwrap().fixed_offset();
 for line in io::stdin().lock().lines() {
  let q:Value=serde_json::from_str(&line.unwrap()).unwrap();
  let points:Vec<UsagePoint>=q["points"].as_array().unwrap().iter().map(|p| UsagePoint {at:now+Duration::seconds(p[0].as_i64().unwrap()),used:p[1].as_f64().unwrap()}).collect();
  let reset=q["reset"].as_i64().map(|s| now+Duration::seconds(s));
  let r=compute(&points,q["used"].as_f64().unwrap(),now,reset,None);
  let result=json!({"status":format!("{:?}",r.status), "rate":r.rate_per_hour, "count":r.sample_count, "span":r.sample_span.num_microseconds().unwrap() as f64/1e6, "left":r.time_left.map(|d|d.num_microseconds().unwrap() as f64/1e6), "shortText":forecast_short(&r,now), "detail":forecast_detail(&r,now)});
  println!("{}",result);
 }
}
