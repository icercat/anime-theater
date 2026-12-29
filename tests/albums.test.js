const test = require("node:test");
const assert = require("node:assert/strict");
const {shelf,seriesTitle} = require("../web/albums.js");
const item=(id,title,...paths)=>({id,title,files:paths.map((path,index)=>({path,index,kind:"video",selected:true,done:100,size:100}))});

test("group seasons, count unique episodes and pick the first episode as cover",()=>{
  const a=item("a","[字幕組] 星之旅 S01 [01-12] [1080p]", "S01E10.mkv","S01E02.mkv","S01E01.mkv","S01E01.mp4","NCOP.mkv");
  const b=item("b","星之旅 第二季","星之旅 第02話.mkv","星之旅 第01話.mkv");
  const result=shelf([a,b]);
  assert.deepEqual(result.albums.map(a=>a.season),[1,2]);
  assert.equal(result.albums[0].show,"星之旅");
  assert.deepEqual(result.albums[0].episodes.map(e=>e.n),[1,2,10]);
  assert.equal(result.albums[0].cover.f.index,2);
  assert.equal(result.singles[0].stem,"NCOP");
});
test("merge individual releases, leave unmatched episodes and films below",()=>{
  const result=shelf([item("a","[A] 風之島 - 02 [1080p]","02.mp4"),item("b","[B] 風之島 - 01 [720p]","01.mp4"),
    item("c","單集 05","05.mp4"),item("d","Theater-Resume-Test-200s","Theater-Resume-Test-200s.mp4")]);
  assert.equal(result.albums.length,1);
  assert.equal(result.albums[0].cover.t.id,"b");
  assert.deepEqual(result.singles.map(e=>e.t.id),["c","d"]);
});
test("respect selection, resume watched item across torrent boundaries, skip unseen side files",()=>{
  const a=item("a","[A] 旅程 - 01","01.mp4","02.mp4","other.txt");
  a.files[1].selected=false; a.files[2].kind="other";
  const b=item("b","旅程 03","03.mp4");
  a.season=b.season="旅程 第三季";
  b.files[0].watched={position:54,duration:200};
  const {albums:[group]}=shelf([a,b]);
  assert.equal(group.season,3);
  assert.equal(group.episodes.length,2);
  assert.equal(group.next.n,3);
  b.files[0].watched.position=191;
  assert.equal(shelf([a,b]).albums[0].next.n,1);
});
test("prefer completed copies and handle absent metadata",()=>{
  const a=item("a","[小組] 重複 第1季","01.mp4","01.mkv","02.mkv");
  a.files[0].done=0;
  const {albums:[group]}=shelf([{id:"pending"},a]);
  assert.equal(group.episodes.length,2);
  assert.equal(group.cover.f.index,1);
  assert.equal(seriesTitle("[字幕組] [輕旅行] [01] [1080p]"),"輕旅行");
});
