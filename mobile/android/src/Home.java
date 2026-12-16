package org.braidmesh.app;

import android.app.*;
import android.content.*;
import android.graphics.*;
import android.graphics.drawable.GradientDrawable;
import android.net.VpnService;
import android.os.Bundle;
import android.text.InputType;
import android.view.*;
import android.widget.*;
import org.json.*;
import java.util.*;
import java.util.concurrent.*;

public final class Home extends Activity {
    int bg=0xfff2f6f5, paper=0xffffffff, ink=0xff142f30, muted=0xff557170, teal=0xff006b61, tint=0xffd7efe9;
    final int white=Color.WHITE;
    LinearLayout body,nav;
    ScrollView scroll;
    int tab;
    boolean resumed, running;
    String last="", shared;
    final ExecutorService worker=Executors.newSingleThreadExecutor();
    final String[] ids={"direct","tailscale","netbird","zerotier","easytier","vnt","relay"};
    final String[] titles={"Braid Direct","Tailscale","NetBird","ZeroTier","EasyTier","VNT","DERP 中继"};
    int dp(int n){return Math.round(n*getResources().getDisplayMetrics().density);}
    GradientDrawable fill(int color,int radius){
        GradientDrawable g=new GradientDrawable();g.setColor(color);g.setCornerRadius(dp(radius));return g;
    }
    LinearLayout box(LinearLayout parent,boolean row,int pad){
        LinearLayout v=new LinearLayout(this);v.setOrientation(row?0:1);
        v.setGravity(row?Gravity.CENTER_VERTICAL:Gravity.START);int p=dp(pad);v.setPadding(p,p,p,p);
        if(parent!=null)parent.addView(v,new LinearLayout.LayoutParams(-1,-2));return v;
    }
    void gap(LinearLayout parent,int height){parent.addView(new Space(this),-1,dp(height));}
    void grow(View v){v.setLayoutParams(new LinearLayout.LayoutParams(0,-2,1));}
    TextView text(LinearLayout parent,String title,int size,int color,boolean bold){
        TextView v=new TextView(this);v.setText(title);v.setTextSize(size);v.setTextColor(color);
        if(bold)v.setTypeface(Typeface.create("sans-serif-medium",0));
        v.setLineSpacing(dp(2),1);parent.addView(v);return v;
    }
    TextView button(LinearLayout parent,String title,int color,int surface,View.OnClickListener click){
        TextView v=text(parent,title,15,color,true);v.setGravity(Gravity.CENTER);
        v.setMinHeight(dp(49));v.setMinWidth(dp(48));v.setPadding(dp(12),dp(8),dp(12),dp(8));
        v.setBackground(fill(surface,15));v.setOnClickListener(click);v.setFocusable(true);
        v.setLayoutParams(new LinearLayout.LayoutParams(-1,-2));return v;
    }
    void section(String title){gap(body,22);text(body,title,18,ink,true);gap(body,10);}
    void row(String title,String sub,String action,View.OnClickListener click){
        LinearLayout r=box(body,true,16);r.setBackground(fill(paper,18));
        LinearLayout labels=box(r,false,0);grow(labels);text(labels,title,16,ink,true);
        if(!sub.isEmpty()){gap(labels,4);text(labels,sub,13,muted,false);}
        if(action!=null)text(r,"  "+action,14,teal,true);
        if(click!=null){r.setOnClickListener(click);r.setFocusable(true);}
        gap(body,7);
    }
    class Weave extends View {
        Weave(){super(Home.this);}
        protected void onDraw(Canvas c){
            Paint p=new Paint(Paint.ANTI_ALIAS_FLAG);p.setStyle(Paint.Style.STROKE);p.setStrokeCap(Paint.Cap.ROUND);
            c.scale(getWidth()/48f,getHeight()/48f);p.setStrokeWidth(5);
            for(int i=0;i<3;i++){
                Path path=new Path();path.moveTo(4,9+i*14);path.cubicTo(18,9+i*14,29,37-i*14,43,37-i*14);
                p.setColor(new int[]{teal,0xff48bfa3,0xff24938a}[i]);c.drawPath(path,p);
            }
        }
    }
    public void onCreate(Bundle b){
        super.onCreate(b);
        boolean dark=(getResources().getConfiguration().uiMode&48)==32;
        if(dark){bg=0xff101b1d;paper=0xff1a2a2c;ink=0xffecf6f3;muted=0xffa8bfba;teal=0xff73decb;tint=0xff203e3c;}
        getWindow().getDecorView().setSystemUiVisibility(dark?0:View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR|View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR);
        getWindow().setStatusBarColor(bg);getWindow().setNavigationBarColor(paper);
        LinearLayout root=box(null,false,0);root.setBackgroundColor(bg);
        root.setOnApplyWindowInsetsListener((v,i)->{v.setPadding(i.getSystemWindowInsetLeft(),i.getSystemWindowInsetTop(),i.getSystemWindowInsetRight(),i.getSystemWindowInsetBottom());return i;});
        LinearLayout head=box(root,true,15);head.addView(new Weave(),dp(37),dp(37));
        grow(text(head,"  Braid",25,ink,true));
        TextView add=button(head,"＋",teal,tint,v->pair(""));add.setLayoutParams(new LinearLayout.LayoutParams(dp(48),dp(48)));add.setTextSize(23);add.setContentDescription("添加设备");
        scroll=new ScrollView(this);root.addView(scroll,new LinearLayout.LayoutParams(-1,0,1));
        body=box(null,false,0);body.setPadding(dp(18),dp(4),dp(18),dp(24));scroll.addView(body);
        nav=box(root,true,7);nav.setBackgroundColor(paper);setContentView(root);
        shared=getIntent().getStringExtra(Intent.EXTRA_TEXT);
        showTab(b==null?0:b.getInt("tab"));
        if(shared!=null && shared.startsWith("braid3:") && shared.length()<4096 && b==null)pair(shared);
    }
    void showTab(int i){
        tab=i;nav.removeAllViews();String[] titles={"设备","网络","活动","设置"};
        for(int j=0;j<4;j++){
            int target=j;TextView v=button(nav,titles[j],i==j?teal:muted,i==j?tint:paper,b->showTab(target));grow(v);v.setSelected(i==j);
        }
        scroll.scrollTo(0,0);reload();
    }
    void reload(){last="";body.removeCallbacks(poll);if(resumed)body.post(poll);}
    final Runnable poll=()->load();
    void load(){
        if(!resumed)return;
        worker.execute(()->{
            String data=Core.call(this,"dashboard");
            runOnUiThread(()->{
                if(!resumed)return;
                String next=tab+data+Tunnel.issue;
                if(!last.equals(next)){
                    last=next;
                    try{render(new JSONObject(data));}
                    catch(Exception e){body.removeAllViews();section("暂时无法读取设备");button(body,"重试",teal,paper,v->reload());}
                }
                body.removeCallbacks(poll);body.postDelayed(poll,2500);
            });
        });
    }
    String channel(String link){
        String id=link.split("/")[0];
        for(int j=0;j<ids.length;j++)if(ids[j].equals(id))return titles[j];
        return id;
    }
    String quality(JSONObject l){
        return Math.round(l.optDouble("rtt_ms"))+" ms · 丢包 "+Math.round(100*l.optDouble("loss_rate",0))+"%";
    }
    void render(JSONObject d)throws Exception{
        running=d.getBoolean("running");JSONObject peers=d.getJSONObject("peers");String ip=d.getString("ip");
        String name=d.getString("name");List<String> names=new ArrayList<>();peers.keys().forEachRemaining(names::add);
        Collections.sort(names);int count=0;
        for(String n:names)if(peers.getJSONObject(n).optJSONObject("best")!=null)count++;
        body.removeAllViews();
        if(tab==0){
            LinearLayout hero=box(body,false,21);
            GradientDrawable g=new GradientDrawable(GradientDrawable.Orientation.TL_BR,new int[]{0xff103f40,0xff096d64});g.setCornerRadius(dp(24));hero.setBackground(g);
            text(hero,"●  "+(running?"虚拟网络已启动":"本机  ·  "+ip),14,0xffb1e9de,true);
            gap(hero,15);
            text(hero,count>0?"已连接":names.isEmpty()?"连接第一台设备":running?"等待设备上线":"网络已断开",25,white,true);
            gap(hero,6);text(hero,names.isEmpty()?"打开电脑上的「手机配对」，扫描一次性二维码":count+" / "+names.size()+" 台设备可达",14,0xffdef7f1,false);
            gap(hero,21);
            if(names.isEmpty()&&!running)button(hero,"扫码加入",0xff07594e,white,v->startActivityForResult(new Intent(this,Scan.class),42));
            else button(hero,running?"断开连接":"连接网络",0xff07594e,white,v->toggle());
            if(Tunnel.issue!=null){gap(body,12);text(body,Tunnel.issue,14,muted,false);}
            section("我的设备");
            row((android.os.Build.MODEL.startsWith("sdk_")?"Android 模拟器":android.os.Build.MODEL)+" · 本机",ip,"复制",v->copy(ip));
            for(String n:names){
                JSONObject p=peers.getJSONObject(n),l=p.optJSONObject("best");
                row(n,p.getString("ip"),l==null?(running?"未连通":"未连接"):Math.round(l.optDouble("rtt_ms"))+" ms  ›",v->details(n,p));
            }
            if(names.isEmpty())row("我的设备卡片","让另一台设备识别此手机","查看  ›",v->myCard());
        }else if(tab==1){
            section("网络连接");
            row("组网地址",ip,running?"已启动":"已断开",v->copy(ip));
            button(body,running?"断开连接":"连接网络",teal,tint,v->toggle());
            section("连接路径");
            for(String n:names){
                JSONObject p=peers.getJSONObject(n);row(n,p.getString("ip"),"详情  ›",v->details(n,p));
            }
            if(names.isEmpty())button(body,"添加设备",teal,paper,v->pair(""));
            section("网络出口");row("本地网络","仅组网流量进入 VPN，互联网仍使用本机网络。",null,null);
        }else if(tab==2){
            section("连接活动");JSONArray events=d.getJSONArray("events");
            if(events.length()==0)row("暂无路径变更","连接后，这里会显示本次会话的路径切换。",null,null);
            for(int i=events.length()-1;i>=0;i--){
                JSONObject event=events.getJSONObject(i);
                String old=event.isNull("old_link")?"未连接":channel(event.getString("old_link"));
                String now=event.isNull("new_link")?"未连接":channel(event.getString("new_link"));
                row(event.optString("peer"),old+" → "+now,android.text.format.DateFormat.format("HH:mm:ss",event.getLong("timestamp")).toString(),null);
            }
        }else{
            section("本机");row(name,ip,"复制",v->copy(ip));row("设备卡片","公开身份与配对地址","查看  ›",v->myCard());
            section("增强连接");JSONArray enabled=d.getJSONArray("drivers");
            row(titles[0],"局域网发现、直连与中继","默认",null);
            for(int i=1;i<ids.length;i++){
                int j=i;boolean on=false;for(int k=0;k<enabled.length();k++)on|=ids[i].equals(enabled.getString(k));
                row(titles[i],"",i==6?"更改  ›":on?"已配置  ›":"设置  ›",v->configure(j));
            }
            text(body,"配置保存在应用私有目录。预览版请使用可撤销的测试凭据。",13,muted,false);
        }
    }
    void details(String n,JSONObject p){
        String ip=p.optString("ip");
        StringBuilder msg=new StringBuilder(ip);
        JSONArray links=p.optJSONArray("links");
        if(links==null || links.length()==0)msg.append("\n\n连接网络后可查看路径质量。");
        else for(int i=0;i<links.length();i++){
            JSONObject l=links.optJSONObject(i);
            msg.append("\n\n").append(channel(l.optString("id")));
            if(l.optBoolean("relay"))msg.append(" · 中继");
            boolean up=l.optString("state").equals("up")&&!l.isNull("rtt_ms");
            if(up&&l.optBoolean("primary"))msg.append(" · 主用");
            msg.append("\n").append(up?quality(l):"未收到探测回复");
        }
        new AlertDialog.Builder(this).setTitle(n).setMessage(msg)
          .setNeutralButton("移除设备",(a,i)->{
              if(running){notice("请先断开网络再移除设备");return;}
              new AlertDialog.Builder(this).setTitle("从本机移除 "+n+"？")
                .setMessage("重新连接需要再次配对。对方的设备列表不会变更。")
                .setNegativeButton("取消",null).setPositiveButton("确认移除",(dlg,j)->{
                    notice(Core.command(getFilesDir().getAbsolutePath(),"remove",n));reload();
                }).show();
          }).setPositiveButton("复制地址",(a,b)->copy(ip)).setNegativeButton("关闭",null).show();
    }
    void copy(String s){
        getSystemService(ClipboardManager.class).setPrimaryClip(ClipData.newPlainText("Braid",s));notice("已复制");
    }
    void myCard(){
        String card=Core.call(this,"card");
        if(!card.startsWith("braid3:")){notice("生成卡片失败");return;}
        LinearLayout pane=box(null,false,20);
        Bitmap b=PairCode.render(card,dp(280));
        if(b!=null){
            ImageView img=new ImageView(this);img.setImageBitmap(b);img.setContentDescription("本机配对二维码");pane.addView(img,-1,dp(252));
        }
        text(pane,"用对方设备识别图片或粘贴卡片。双方都要保存对方的卡片。卡片长期有效，仅分享给可信设备。",14,muted,false);
        pane.setBackgroundColor(paper);
        new AlertDialog.Builder(this).setTitle("我的设备卡片").setView(pane)
          .setPositiveButton("复制卡片",(a,i)->copy(card))
          .setNeutralButton("分享",(a,i)->startActivity(Intent.createChooser(new Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT,card),"分享设备卡片")))
          .setNegativeButton("关闭",null).show();
    }
    EditText field(LinearLayout parent,String hint,boolean password){
        EditText v=new EditText(this);v.setHint(hint);v.setHintTextColor(muted);v.setTextColor(ink);
        v.setSingleLine(true);v.setTextSize(15);v.setSaveEnabled(false);v.setMinimumHeight(dp(52));
        v.setInputType(InputType.TYPE_CLASS_TEXT|InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS|(password?InputType.TYPE_TEXT_VARIATION_PASSWORD:InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD));parent.addView(v,-1,-2);return v;
    }
    boolean joining;
    void joinOnce(String code){
        if(joining)return;
        String dir=getFilesDir().getAbsolutePath();
        String info=Core.command(dir,"pairInfo",code);
        if(info.startsWith("!")){notice(info.substring(1));return;}
        joining=true;
        AlertDialog waiting=new AlertDialog.Builder(this).setTitle("等待电脑确认")
            .setMessage(info+"\n\n请核对两端数字，一致后在电脑上允许加入。随后会自动连接。")
            .setCancelable(false).setNegativeButton("取消",(a,b)->Core.command(dir,"pairCancel","")).show();
        worker.execute(()->{
            String answer=Core.command(dir,"pairJoin",code);
            runOnUiThread(()->{
                joining=false;
                if(isDestroyed()||isFinishing())return;
                waiting.dismiss();
                if(answer.startsWith("!")){notice(answer.substring(1));return;}
                if(running)reload();else toggle();
            });
        });
    }
    void pair(String code){
        if((code.startsWith("braid4:")||code.startsWith("braid5:"))){joinOnce(code);return;}
        LinearLayout panel=box(null,false,20);panel.setBackgroundColor(paper);
        text(panel,"扫码、选择图片或粘贴一次性邀请码。手动交换卡片需先设置中继。",14,muted,false);
        gap(panel,12);button(panel,"查看本机二维码",teal,tint,v->myCard());
        gap(panel,16);EditText input=field(panel,"粘贴邀请码或设备卡片",false);
        input.setText(code);gap(panel,12);
        AlertDialog dialog=new AlertDialog.Builder(this).setTitle("添加设备").setView(panel).setNegativeButton("取消",null).setPositiveButton("核对设备",null).create();
        button(panel,"扫码加入",teal,tint,v->{dialog.dismiss();startActivityForResult(new Intent(this,Scan.class),42);});
        button(panel,"从图片识别二维码",teal,tint,v->{dialog.dismiss();PairCode.scan(this);});
        dialog.show();
        dialog.getButton(-1).setOnClickListener(v->{
            String s=input.getText().toString().trim();
            if(s.length()<4096 && (s.startsWith("braid4:")||s.startsWith("braid5:"))){dialog.dismiss();joinOnce(s);return;}
            if(running){notice("请先断开网络再添加设备");return;}
            if(!s.startsWith("braid3:")||s.length()>=4096){input.setError("需要一次性邀请码或设备卡片");return;}
            String info=Core.command(getFilesDir().getAbsolutePath(),"preview",s);
            if(info.startsWith("!")){input.setError(info.substring(1));return;}
            new AlertDialog.Builder(this).setTitle("信任这台设备？").setMessage(info+"\n\n请通过可信渠道核对公钥。")
              .setNegativeButton("返回",null).setPositiveButton("确认添加",(a,b)->{
                 String r=Core.command(getFilesDir().getAbsolutePath(),"accept",s);
                 if(r.startsWith("!")){notice("未保存，请检查卡片或配对状态");return;}
                 dialog.dismiss();showTab(0);notice("已保存，请确保对方也保存了本机卡片");
              }).show();
        });
    }
    void configure(int i){
        if(running){notice("请先断开网络再调整通道");return;}
        String[] labels;
        if(i==4)labels=new String[]{"网络名称","网络密码","本机 EasyTier IPv4 地址","入口地址，如 tcp://主机:端口"};
        else if(i==5)labels=new String[]{"服务器 IP:端口 或 tcp://IP:端口","组网编号","本机 VNT IPv4 地址","加密密码"};
        else labels=new String[]{new String[]{"","Auth Key","Setup Key","16 位网络 ID","","","HTTPS 中继地址"}[i]};
        LinearLayout panel=box(null,false,20);panel.setBackgroundColor(paper);
        text(panel,new String[]{"","从 Tailscale 管理台的 Keys 页面创建授权密钥。","在 NetBird 管理台创建用于注册设备的 Setup Key。","输入 ZeroTier Central 的网络 ID，加入后由管理员批准。","双方使用相同网络名称与密码，设备地址需各不相同。多个入口用逗号隔开。","使用可信的 VNT 服务，双方使用相同组网编号与密码。","手动交换卡片前，双方需设置相同的 HTTPS 中继地址。局域网扫码无需设置。"}[i],14,muted,false);
        EditText[] values=new EditText[labels.length];
        for(int x=0;x<labels.length;x++)values[x]=field(panel,labels[x],i<=2||x==1||x==3&&i==5);
        ScrollView pane=new ScrollView(this);pane.addView(panel);
        AlertDialog.Builder b=new AlertDialog.Builder(this).setTitle(titles[i]).setView(pane).setPositiveButton("保存",null).setNegativeButton("取消",null);
        if(i!=6)b.setNeutralButton("停用",(a,y)->save(ids[i]+":off"));
        AlertDialog dlg=b.show();
        dlg.getButton(-1).setOnClickListener(v->{
            String[] s=new String[labels.length];
            for(int x=0;x<s.length;x++){
                s[x]=values[x].getText().toString().trim();
                if(s[x].isEmpty()){values[x].setError("请输入"+labels[x]);return;}
            }
            try{
                String data=s[0];
                if(i==4)data=new JSONObject().put("network_name",s[0]).put("network_secret",s[1]).put("ip",s[2]).put("peers",new JSONArray(Arrays.asList(s[3].split("\\s*[,，]\\s*")))).toString();
                if(i==5)data=new JSONObject().put("server",s[0]).put("token",s[1]).put("ip",s[2]).put("password",s[3]).toString();
                if(data.equals("off")){notice("请使用停用按钮");return;}
                if(save(ids[i]+":"+data))dlg.dismiss();
            }catch(JSONException e){notice("请检查配置");}
        });
    }
    boolean save(String s){
        String r=Core.command(getFilesDir().getAbsolutePath(),"channel",s);
        if(r.startsWith("!")){notice(r.substring(1));return false;}
        reload();notice(r);return true;
    }
    void notice(String s){Toast.makeText(this,s,Toast.LENGTH_LONG).show();}
    void toggle(){
        if(running){startService(new Intent(this,Tunnel.class).setAction("disconnect"));return;}
        Intent consent=VpnService.prepare(this);
        if(consent!=null)startActivityForResult(consent,1);else connect();
    }
    void connect(){Tunnel.issue=null;startForegroundService(new Intent(this,Tunnel.class));}
    protected void onActivityResult(int request,int result,Intent data){
        super.onActivityResult(request,result,data);
        if(request==42){
            if(result==RESULT_OK && data!=null)pair(data.getStringExtra("card"));
            return;
        }
        if(PairCode.result(this,request,result,data,this::pair))return;
        if(request==1 && result==RESULT_OK)connect();
    }
    protected void onResume(){super.onResume();resumed=true;reload();}
    protected void onPause(){resumed=false;body.removeCallbacks(poll);super.onPause();}
    protected void onSaveInstanceState(Bundle b){b.putInt("tab",tab);super.onSaveInstanceState(b);}
    protected void onDestroy(){if(joining)Core.command(getFilesDir().getAbsolutePath(),"pairCancel","");worker.shutdownNow();super.onDestroy();}
}
