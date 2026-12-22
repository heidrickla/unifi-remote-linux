// Test target: draws a picture that can be checked and reports the input it receives, one JSON line each.
imports.gi.versions.Gtk='4.0'; imports.gi.versions.Gdk='4.0';
const {Gtk,Gdk,GLib,Gio,Graphene}=imports.gi;
const out=o=>print(JSON.stringify(o));
const rgba=(r,g,b)=>new Gdk.RGBA({red:r/255,green:g/255,blue:b/255,alpha:1});
let mode='still', tick=0, drawn=[];
const Area=imports.gi.GObject.registerClass(class extends Gtk.Widget{
  vfunc_snapshot(s){
    const W=this.get_width(),H=this.get_height(); const rect=(c,x,y,w,h)=>s.append_color(c,new Graphene.Rect().init(x,y,w,h));
    rect(rgba(40,60,80),0,0,W,H);
    const cs=[[255,0,0],[0,255,0],[0,0,255],[255,255,255],[0,0,0],[255,255,0],[0,255,255],[255,0,255]];
    cs.forEach((c,i)=>rect(rgba(...c),i*W/8,0,W/8,H/8));
    if(mode==='clock'){ // 32 bits of the monotonic clock in microseconds, as blocks
      const t=GLib.get_monotonic_time()%4294967296; drawn.push([this.get_frame_clock().get_frame_counter(),t]);
      for(let i=0;i<32;i++) rect((Math.floor(t/2**(31-i))&1)?rgba(255,255,255):rgba(0,0,0),i*W/32,H/4,W/32,H/8);
      rect(rgba(200,200,0),(tick*16)%W,H/2,W/8,H/4);
    }
    if(mode==='noise'){ // text that changes whole in every picture: its size follows the bitrate
      let t=''; for(let y=0;y<18;y++){for(let x=0;x<90;x++)t+=String.fromCharCode(33+Math.random()*90);t+='\n';}
      s.save();s.translate(new Graphene.Point().init(10,H*3/8));s.append_layout(this.create_pango_layout(t),rgba(230,230,230));s.restore();}
    if(mode==='text'){const l=this.create_pango_layout(('The quick brown fox jumps over the lazy dog 0123456789 '.repeat(4)+'\n').repeat(60));s.save();s.translate(new Graphene.Point().init(10,H/4));s.append_layout(l,rgba(230,230,230));s.restore();}
  }
});
const app=new Gtk.Application({flags:Gio.ApplicationFlags.NON_UNIQUE});
app.connect('activate',()=>{
  const w=new Gtk.ApplicationWindow({application:app}); const o=new Gtk.Overlay(); const a=new Area(); o.set_child(a);
  const tv=new Gtk.TextView({halign:Gtk.Align.END,valign:Gtk.Align.END,width_request:400,height_request:120}); o.add_overlay(tv);
  w.set_child(o); w.fullscreen();
  tv.buffer.connect('changed',()=>out({text:tv.buffer.text}));
  const k=new Gtk.EventControllerKey({propagation_phase:Gtk.PropagationPhase.CAPTURE});
  k.connect('key-pressed',(_,v,c,s)=>{out({key:c-8,down:true,sym:Gdk.keyval_name(v),caps:!!(s&Gdk.ModifierType.LOCK_MASK)});return false;});
  k.connect('key-released',(_,v,c)=>out({key:c-8,down:false})); w.add_controller(k);
  const m=new Gtk.EventControllerMotion(); m.connect('motion',(_,x,y)=>out({x,y})); w.add_controller(m);
  const sc=new Gtk.EventControllerScroll({flags:Gtk.EventControllerScrollFlags.BOTH_AXES,propagation_phase:Gtk.PropagationPhase.CAPTURE}); sc.connect('scroll',(c,dx,dy)=>{out({dx,dy,unit:c.get_unit()});return true;}); w.add_controller(sc);
  const cl=new Gtk.EventControllerLegacy({propagation_phase:Gtk.PropagationPhase.CAPTURE}); cl.connect('event',(_,e)=>{const t=e.get_event_type(); if(t===Gdk.EventType.BUTTON_PRESS||t===Gdk.EventType.BUTTON_RELEASE){out({button:e.get_button(),down:t===Gdk.EventType.BUTTON_PRESS});} return false;}); w.add_controller(cl);
  a.add_tick_callback((_,clock)=>{
    // When each picture of the clock was on the screen, as the compositor told it.
    while(drawn.length){const f=clock.get_timings(drawn[0][0]); if(f&&!f.get_complete())break; const [,clk]=drawn.shift(); if(f)out({clock:clk,shown:f.get_presentation_time()});}
    if(mode==='clock'||mode==='noise'){tick++;a.queue_draw();}return true;});
  const cb=w.get_clipboard(); cb.connect('changed',()=>{if(!cb.is_local())cb.read_text_async(null,(c,r)=>{try{out({clipboard:c.read_text_finish(r)})}catch(e){out({clipboardError:e.message})}});});
  const inp=new Gio.DataInputStream({base_stream:new imports.gi.GioUnix.InputStream({fd:0})});
  const next=()=>inp.read_line_async(0,null,(i,r)=>{const [l]=i.read_line_finish_utf8(r); if(l===null){app.quit();return;}
    const [cmd,...rest]=l.split(' '); const arg=rest.join(' ');
    if(cmd==='mode'){mode=arg;a.queue_draw();} if(cmd==='copy')cb.set(JSON.parse(arg)); if(cmd==='focus')tv.grab_focus(); if(cmd==='clear')tv.buffer.text=''; if(cmd==='windowed')w.unfullscreen();
    out({done:cmd}); next();}); next();
  w.present(); out({ready:true});
});
app.run([]);
