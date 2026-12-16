package org.braidmesh.app;

import android.app.*;
import android.content.Intent;
import android.net.*;
import android.os.ParcelFileDescriptor;
import java.io.*;
import java.util.Arrays;
import java.util.concurrent.*;

public final class Tunnel extends VpnService {
    static volatile String issue;
    volatile boolean active;
    ParcelFileDescriptor vpn;
    Thread input,output;
    ConnectivityManager cm;
    final ScheduledExecutorService changes=Executors.newSingleThreadScheduledExecutor();
    ScheduledFuture<?> pending;
    Network last;
    final ConnectivityManager.NetworkCallback callback=new ConnectivityManager.NetworkCallback(){
        public void onAvailable(Network n){scheduleRefresh();}
        public void onLost(Network n){scheduleRefresh();}
        public void onCapabilitiesChanged(Network n,NetworkCapabilities caps){scheduleRefresh();}
    };
    synchronized void scheduleRefresh(){
        if(!active)return;
        if(pending!=null)pending.cancel(false);
        pending=changes.schedule(this::refreshRoute,650,TimeUnit.MILLISECONDS);
    }
    synchronized void refreshRoute(){
        if(!active)return;
        Network n=cm.getActiveNetwork();
        if(n==null || n.equals(last))return;
        NetworkCapabilities caps=cm.getNetworkCapabilities(n);
        if(caps==null || !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN))return;
        last=n;
        setUnderlyingNetworks(new Network[]{n});
        String result=Core.call(this,"networkChanged");
        if(result.startsWith("!"))issue="切换网络失败，请重试";
    }
    public int onStartCommand(Intent intent,int flags,int id){
        if(intent!=null && "disconnect".equals(intent.getAction())){
            shutdown();stopSelf();return START_NOT_STICKY;
        }
        if(active)return START_NOT_STICKY;
        getSystemService(NotificationManager.class).createNotificationChannel(
            new NotificationChannel("vpn","Braid",NotificationManager.IMPORTANCE_LOW));
        startForeground(7,new Notification.Builder(this,"vpn").setSmallIcon(android.R.drawable.stat_sys_upload_done)
            .setContentTitle("Braid").setContentText("虚拟网络运行中").build());
        try{
            String[] i=Core.call(this,"info").split("[|]");
            vpn=new Builder().setSession("Braid").addAddress(i[0],Integer.parseInt(i[2]))
                .addRoute(i[1],Integer.parseInt(i[2])).setMtu(Integer.parseInt(i[3]))
                .addDisallowedApplication(getPackageName()).setBlocking(true).establish();
            if(vpn==null)throw new IOException("未获得 VPN 权限");
            String start=Core.call(this,"start");
            if(!start.equals("started"))throw new IOException(start);
            active=true;
            issue=null;
            cm=getSystemService(ConnectivityManager.class);
            last=cm.getActiveNetwork();
            cm.registerNetworkCallback(new NetworkRequest.Builder()
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN).build(),callback);
            FileInputStream in=new FileInputStream(vpn.getFileDescriptor());
            FileOutputStream out=new FileOutputStream(vpn.getFileDescriptor());
            input=new Thread(()->{
                byte[] buf=new byte[1600];
                try{while(active){int n=in.read(buf);if(n<0)break;if(n>0)Core.send(Arrays.copyOf(buf,n));}}
                catch(IOException e){if(active)issue="读取虚拟网卡失败";}
                if(active)stopSelf();
            });
            output=new Thread(()->{
                try{while(active){byte[] p=Core.read();if(active && p!=null)out.write(p);}}
                catch(IOException e){if(active){issue="写入虚拟网卡失败";stopSelf();}}
            });
            input.start();output.start();
        }catch(Exception e){issue="连接失败 · "+e.getMessage();stopSelf();}
        return START_NOT_STICKY;
    }
    public void onRevoke(){shutdown();stopSelf();}
    public void onDestroy(){shutdown();super.onDestroy();}
    private synchronized void shutdown(){
        active=false;
        if(cm!=null){try{cm.unregisterNetworkCallback(callback);}catch(IllegalArgumentException ignored){}cm=null;}
        changes.shutdownNow();
        if(vpn!=null)try{vpn.close();}catch(IOException ignored){}
        vpn=null;
        Core.call(this,"stop");
        stopForeground(STOP_FOREGROUND_REMOVE);
    }
}
