package org.braidmesh.app;

import android.app.*;
import android.content.Intent;
import android.net.*;
import android.os.ParcelFileDescriptor;
import java.io.*;
import java.util.*;
import java.util.concurrent.*;

public final class Tunnel extends VpnService {
    static volatile String issue;
    static final long REFRESH_DELAY_MS=650;
    static final long RETRY_DELAY_MS=2000;
    final Object state=new Object();
    volatile boolean active;
    volatile long generation;
    ParcelFileDescriptor vpn;
    Thread input,output;
    ConnectivityManager cm;
    ScheduledExecutorService changes;
    ScheduledFuture<?> pending;
    long pendingAtMs;
    Network last,callbackNetwork;
    String lastKey;
    boolean refreshIssue;
    final ConnectivityManager.NetworkCallback callback=new ConnectivityManager.NetworkCallback(){
        @Override public void onAvailable(Network n){
            synchronized(state){if(active && usableLocked(n))callbackNetwork=n;}
            scheduleRefresh();
        }
        @Override public void onLosing(Network n,int maxMsToLive){scheduleRefresh();}
        @Override public void onLost(Network n){
            synchronized(state){if(n.equals(callbackNetwork))callbackNetwork=null;}
            scheduleRefresh();
        }
        @Override public void onCapabilitiesChanged(Network n,NetworkCapabilities caps){
            synchronized(state){
                if(active && usableCaps(caps))callbackNetwork=n;
                else if(n.equals(callbackNetwork))callbackNetwork=null;
            }
            scheduleRefresh();
        }
        @Override public void onLinkPropertiesChanged(Network n,LinkProperties lp){scheduleRefresh();}
        @Override public void onUnavailable(){
            synchronized(state){callbackNetwork=null;}
            scheduleRefresh();
        }
    };
    static boolean usableCaps(NetworkCapabilities caps){
        return caps!=null
            && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN);
    }
    boolean usableLocked(Network n){
        if(n==null || cm==null)return false;
        return usableCaps(cm.getNetworkCapabilities(n));
    }
    Network selectNetworkLocked(){
        if(cm==null)return null;
        Network n=cm.getActiveNetwork();
        if(usableLocked(n))return n;
        if(usableLocked(callbackNetwork))return callbackNetwork;
        return null;
    }
    static void appendSorted(StringBuilder b,Collection<?> items){
        b.append('|');
        if(items==null)return;
        List<String> values=new ArrayList<>();
        for(Object item:items)values.add(String.valueOf(item));
        Collections.sort(values);
        b.append(values);
    }
    String networkKeyLocked(Network n){
        StringBuilder b=new StringBuilder();
        b.append(n.toString());
        NetworkCapabilities caps=cm.getNetworkCapabilities(n);
        if(caps!=null){
            b.append("|t=");
            for(int type:new int[]{NetworkCapabilities.TRANSPORT_CELLULAR,NetworkCapabilities.TRANSPORT_WIFI,
                    NetworkCapabilities.TRANSPORT_ETHERNET,NetworkCapabilities.TRANSPORT_BLUETOOTH,
                    NetworkCapabilities.TRANSPORT_WIFI_AWARE}){
                if(caps.hasTransport(type))b.append(type).append(",");
            }
            b.append(caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)?'I':'-');
            b.append(caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)?'V':'-');
            b.append(caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)?'N':'-');
        }
        LinkProperties lp=cm.getLinkProperties(n);
        if(lp!=null){
            b.append("|i=").append(lp.getInterfaceName());
            if(android.os.Build.VERSION.SDK_INT>=29)b.append("|m=").append(lp.getMtu());
            appendSorted(b,lp.getLinkAddresses());
            appendSorted(b,lp.getRoutes());
            appendSorted(b,lp.getDnsServers());
            b.append("|d=").append(lp.getDomains());
        }
        return b.toString();
    }
    void scheduleRefresh(){scheduleRefresh(REFRESH_DELAY_MS);}
    void scheduleRefresh(long delayMs){
        synchronized(state){
            if(!active || changes==null)return;
            long targetAtMs=TimeUnit.NANOSECONDS.toMillis(System.nanoTime())+delayMs;
            if(pending!=null && !pending.isDone()){
                if(targetAtMs>=pendingAtMs)return;
                pending.cancel(false);
            }
            try{
                pending=changes.schedule(this::refreshRoute,delayMs,TimeUnit.MILLISECONDS);
                pendingAtMs=targetAtMs;
            }catch(RejectedExecutionException ignored){pending=null;pendingAtMs=0;}
        }
    }
    void refreshRoute(){
        final long gen;
        final Network n;
        final String key;
        final boolean changed;
        synchronized(state){
            pending=null;
            pendingAtMs=0;
            if(!active || cm==null)return;
            gen=generation;
            n=selectNetworkLocked();
            if(n==null){
                boolean had=last!=null || lastKey!=null;
                if(!had)return;
                key=null;
                changed=false;
            }else{
                key=networkKeyLocked(n);
                changed=!n.equals(last) || !key.equals(lastKey);
                if(!changed && !refreshIssue)return;
            }
        }
        if(!current(gen))return;
        if(n==null){
            try{
                setUnderlyingNetworks(null);
            }catch(RuntimeException e){
                synchronized(state){
                    if(!current(gen))return;
                    refreshIssue=true;
                    issue="切换网络失败，请重试";
                    scheduleRefresh(RETRY_DELAY_MS);
                }
                return;
            }
            synchronized(state){
                if(!current(gen))return;
                last=null;lastKey=null;
                if(selectNetworkLocked()!=null)scheduleRefresh(REFRESH_DELAY_MS);
            }
            return;
        }
        if(changed){
            try{
                setUnderlyingNetworks(new Network[]{n});
            }catch(RuntimeException e){
                synchronized(state){
                    if(!current(gen))return;
                    refreshIssue=true;
                    issue="切换网络失败，请重试";
                    scheduleRefresh(RETRY_DELAY_MS);
                }
                return;
            }
        }
        if(!current(gen))return;
        String result=Core.call(this,"networkChanged");
        synchronized(state){
            if(!current(gen))return;
            if(changed){
                last=n;lastKey=key;
            }
            if(result.startsWith("!")){
                refreshIssue=true;
                issue="切换网络失败，请重试";
                scheduleRefresh(RETRY_DELAY_MS);
            }else if(refreshIssue){
                refreshIssue=false;
                if("切换网络失败，请重试".equals(issue))issue=null;
            }
            Network now=selectNetworkLocked();
            if(now==null || !now.equals(n) || !key.equals(networkKeyLocked(now))){
                scheduleRefresh(REFRESH_DELAY_MS);
            }
        }
    }
    boolean current(long gen){return active && generation==gen;}
    void seedNetworkLocked(){
        Network n=selectNetworkLocked();
        if(n==null)return;
        last=n;
        lastKey=networkKeyLocked(n);
        try{setUnderlyingNetworks(new Network[]{n});}catch(RuntimeException ignored){}
    }
    @Override
    public int onStartCommand(Intent intent,int flags,int id){
        if(intent!=null && "disconnect".equals(intent.getAction())){
            shutdown();stopSelf();return START_NOT_STICKY;
        }
        synchronized(state){if(active)return START_STICKY;}
        boolean started=false;
        try{
            getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel("vpn","Braid",NotificationManager.IMPORTANCE_LOW));
            startForeground(7,new Notification.Builder(this,"vpn").setSmallIcon(android.R.drawable.stat_sys_upload_done)
                .setContentTitle("Braid").setContentText("虚拟网络运行中").build());
            String[] i=Core.call(this,"info").split("[|]");
            if(i.length<4)throw new IOException("配置无效");
            vpn=new Builder().setSession("Braid").addAddress(i[0],Integer.parseInt(i[2]))
                .addRoute(i[1],Integer.parseInt(i[2])).setMtu(Integer.parseInt(i[3]))
                .addDisallowedApplication(getPackageName()).setBlocking(true).establish();
            if(vpn==null)throw new IOException("未获得 VPN 权限");
            String start=Core.call(this,"start");
            if(!start.equals("started"))throw new IOException(start);
            ConnectivityManager manager=getSystemService(ConnectivityManager.class);
            if(manager==null)throw new IOException("网络服务不可用");
            ScheduledExecutorService executor=Executors.newSingleThreadScheduledExecutor(r->{
                Thread t=new Thread(r,"braid-network");t.setDaemon(true);return t;
            });
            final long gen;
            synchronized(state){
                generation++;
                gen=generation;
                cm=manager;
                changes=executor;
                pending=null;
                pendingAtMs=0;
                last=null;lastKey=null;callbackNetwork=null;
                refreshIssue=false;
                active=true;
            }
            issue=null;
            try{
                manager.registerNetworkCallback(new NetworkRequest.Builder()
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN).build(),callback);
            }catch(RuntimeException e){
                issue="监听网络变化失败";
            }
            synchronized(state){if(current(gen))seedNetworkLocked();}
            ParcelFileDescriptor fd=vpn;
            FileInputStream in=new FileInputStream(fd.getFileDescriptor());
            FileOutputStream out=new FileOutputStream(fd.getFileDescriptor());
            input=new Thread(()->{
                byte[] buf=new byte[1600];
                try{
                    while(current(gen)){
                        int n=in.read(buf);
                        if(n<0)break;
                        if(n>0 && current(gen))Core.send(Arrays.copyOf(buf,n));
                    }
                }catch(IOException e){
                    if(current(gen))issue="读取虚拟网卡失败";
                }
                if(current(gen))stopSelf();
            },"braid-input");
            output=new Thread(()->{
                try{
                    while(current(gen)){
                        byte[] p=Core.read();
                        if(current(gen) && p!=null)out.write(p);
                    }
                }catch(IOException e){
                    if(current(gen)){issue="写入虚拟网卡失败";stopSelf();}
                }
            },"braid-output");
            input.start();output.start();
            started=true;
        }catch(Exception e){
            issue="连接失败 · "+e.getMessage();
            shutdown();
            stopSelf();
        }
        return started?START_STICKY:START_NOT_STICKY;
    }
    @Override public void onRevoke(){shutdown();stopSelf();}
    @Override public void onDestroy(){shutdown();super.onDestroy();}
    private void shutdown(){
        ConnectivityManager manager;
        ScheduledExecutorService executor;
        ParcelFileDescriptor descriptor;
        synchronized(state){
            active=false;
            generation++;
            pending=null;
            pendingAtMs=0;
            last=null;lastKey=null;callbackNetwork=null;
            refreshIssue=false;
            manager=cm;cm=null;
            executor=changes;changes=null;
            descriptor=vpn;vpn=null;
        }
        if(manager!=null)try{manager.unregisterNetworkCallback(callback);}catch(RuntimeException ignored){}
        if(executor!=null)executor.shutdownNow();
        if(descriptor!=null)try{descriptor.close();}catch(IOException ignored){}
        Core.call(this,"stop");
        stopForeground(STOP_FOREGROUND_REMOVE);
    }
}
