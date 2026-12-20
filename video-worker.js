// One shared gain for both channels and the entire selection. Leave 1 dB of
// headroom for AAC reconstruction without compressing or boosting quiet tracks.
function movieAudio({sampleRate,start,end,mix,vocal,source,stereo}){
  const rate=sampleRate===44100?44100:48000;
  const samples=Math.max(1,Math.round((end-start)*rate));
  const planes=source==='voice'?[vocal,vocal]:stereo||[mix,mix];
  const subtract=source==='backing'?vocal:null;
  const origin=start*sampleRate;
  const last=Math.min(mix.length-1,Math.ceil(origin+(samples-1)*sampleRate/rate));
  let peak=0;
  for(let i=Math.floor(origin);i<=last;i++){
    const sub=subtract?subtract[i]:0;
    peak=Math.max(peak,Math.abs(planes[0][i]-sub),Math.abs(planes[1][i]-sub));
  }
  const gain=Math.min(1,10**(-1/20)/(peak||1));
  function packet(index){
    const data=new Float32Array(2048);
    const count=Math.min(1024,samples-index);
    for(let j=0;j<count;j++){
      const pos=origin+(index+j)*sampleRate/rate;
      const p=Math.min(last,Math.floor(pos)),q=Math.min(last,p+1),frac=pos-p;
      const sub=subtract?subtract[p]+frac*(subtract[q]-subtract[p]):0;
      for(let ch=0;ch<2;ch++){
        const s=planes[ch];
        data[ch*1024+j]=(s[p]+frac*(s[q]-s[p])-sub)*gain;
      }
    }
    return data;
  }
  return {rate,samples,packet};
}

// A deterministic offline export. Render one video frame per output time and
// feed the AAC encoder complete 1024-sample packets on the same audio clock.
async function encodeMovie(project,sink,progress){
  const {width,height,fps,start}=project;
  const {rate,samples,packet}=movieAudio(project);
  const mux=createMovieMux({width,height,fps,rate,samples});
  const audioConfig={codec:'mp4a.40.2',sampleRate:rate,numberOfChannels:2,bitrate:192000,aac:{format:'aac'}};
  const bitrate=Math.round((height*width/2073600)*(fps===60?15:10)*1e6);
  let videoConfig;
  if(typeof VideoEncoder==='undefined'||typeof AudioEncoder==='undefined'||typeof OffscreenCanvas==='undefined')
    throw Error('当前环境缺少离线编码支持，请更新系统或浏览器');
  for(const codec of ['avc1.64002a','avc1.4d002a','avc1.42002a']){
    const config={codec,width,height,framerate:fps,bitrate,latencyMode:'quality',avc:{format:'avc'}};
    if((await VideoEncoder.isConfigSupported(config)).supported){videoConfig=config;break}
  }
  if(!videoConfig)throw Error('当前设备不支持此 H.264 规格，请尝试 720p、30 帧或更新系统或浏览器');
  if(!(await AudioEncoder.isConfigSupported(audioConfig)).supported)
    throw Error('系统未提供 AAC 编码器，请更新系统或浏览器');
  const canvas=new OffscreenCanvas(width,height);
  const draw=createVideoScene(canvas,project,project.art);
  let parts=[],size=0,error,videoCount=0;
  function fail(e){error??=e}
  function output(video){
    return (chunk,metadata)=>{
      if(error)return;
      try{
        mux.add(video,chunk,metadata?.decoderConfig);
        const bytes=new Uint8Array(chunk.byteLength);
        chunk.copyTo(bytes);parts.push(bytes);size+=bytes.length;
        if(video)videoCount++;
      }catch(e){fail(e)}
    };
  }
  async function write(){
    if(!size)return;
    const data=new Uint8Array(size);
    let offset=0;
    for(const p of parts){data.set(p,offset);offset+=p.length}
    parts=[];size=0;
    await sink('append',data);
  }
  const video=new VideoEncoder({output:output(true),error:fail});
  const audio=new AudioEncoder({output:output(false),error:fail});
  // Waiting for dequeue rather than a display refresh also works minimized.
  async function space(encoder,max){
    while(encoder.encodeQueueSize>max && !error){
      await new Promise(resolve=>{
        const done=()=>{clearTimeout(timeout);encoder.removeEventListener('dequeue',done);resolve()};
        const timeout=setTimeout(done,500);
        encoder.addEventListener('dequeue',done,{once:true});
      });
    }
    if(error)throw error;
  }
  try{
    video.configure(videoConfig);audio.configure(audioConfig);
    await sink('begin',mux.reserve);
    let pcm=0,last=-Infinity;
    for(let i=0;i<mux.frames;i++){
      await space(video,6);
      if(size>1024*1024)await write();
      while(pcm<samples && pcm<(i+1)*rate/fps){
        await space(audio,12);
        const data=packet(pcm);
        const block=new AudioData({format:'f32-planar',sampleRate:rate,numberOfFrames:1024,numberOfChannels:2,
          timestamp:Math.round(pcm*1e6/rate),data,transfer:[data.buffer]});
        try{audio.encode(block)}finally{block.close()}
        pcm+=1024;
      }
      const us=Math.round(i*1e6/fps);
      draw(start+i/fps);
      const frame=new VideoFrame(canvas,{timestamp:us,duration:Math.round((i+1)*1e6/fps)-us});
      try{video.encode(frame,{keyFrame:i%(fps*2)===0})}finally{frame.close()}
      if(performance.now()-last>240){
        last=performance.now();progress(videoCount,mux.frames);
      }
    }
    await Promise.all([audio.flush(),video.flush()]);
    if(error)throw error;
    await write();
    const header=mux.finish();
    progress(mux.frames,mux.frames);
    await sink('finish',header);
  }catch(e){throw error||e}
  finally{
    if(video.state!=='closed')video.close();
    if(audio.state!=='closed')audio.close();
    project.art?.close();
  }
}

function runMovieWorker(){
  let ack;
  function sink(type,data){
    return new Promise(resolve=>{
      ack=resolve;
      postMessage({type,data},data.buffer?[data.buffer]:[]);
    });
  }
  onmessage=async e=>{
    if(e.data==='ack'){ack?.();ack=null;return}
    try{
      await encodeMovie(e.data,sink,(count,total)=>postMessage({type:'progress',count,total}));
    }catch(err){
      postMessage({type:'error',message:err.message||String(err)});
    }
  };
}
if(typeof module!=='undefined')module.exports=movieAudio;
