const assert=require("node:assert/strict");
require("../extension/graduation.js");
const fixtures={
  keep:["28届实习","2028 届、2029 届","28/29届","27届-29届","27至29届","27届及以后","28届及以前","28届之前（含28届）","2028年毕业生","2028年6月毕业","28届后端开发","28届前端开发","欢迎28届","届别不限","28届优先","仅限2027届或2028届","应届生","优先27届","27届优先","欢迎27届毕业生","AI实习生","28级学生","招聘截止2028年","2027年实习项目","29届","2028届以后","27届之后","26届、27届、28届","27/29届","27届或以上","非27届","不招27届","27届及之后","2027年及以后毕业","2027届（优先）","27届前端开发，28届也可","2028届之前（含）","2027届及以上"],
  earlier:["27届实习","只招2027届毕业生","28届之前","28届以前","27届及以前","2027年毕业生","26/27届","仅招27届后端开发","26至27届","2027年及以前毕业","毕业时间早于2028届","2027届及之前","2027年6月毕业","AI 研发（限 27 届）"]
};
for(const [expected,examples] of Object.entries(fixtures)){
  for(const text of examples){
    assert.equal(classifyGraduation(text,2028),expected,text);
    assert.equal(classifyGraduation(text,null),"unfiltered");
  }
}
assert.equal(classifyGraduation("27届及以前",2026),"keep");
assert.equal(classifyGraduation("27届及以前",2029),"earlier");
for (const [text,target,expected] of [
  ["仅限2039届",2040,"earlier"],["2040届前端开发",2040,"keep"],
  ["仅限40届",2041,"earlier"],["40/41届",2041,"keep"],
  ["2040年及以前毕业",2041,"earlier"],["2040年12月毕业",2041,"earlier"],
  ["1999届",2000,"earlier"],["99/00届",2000,"keep"],["99届",2000,"earlier"],
  ["2099届",2100,"earlier"],["2100届",2100,"keep"],["2198届",2199,"earlier"],
  ["第18届创新大赛",2028,"keep"],["欢迎2040届",2041,"keep"],["不限制届别",2199,"keep"]
])assert.equal(classifyGraduation(text,target),expected,text);
console.log("Graduation rule tests passed");
