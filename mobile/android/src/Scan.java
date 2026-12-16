package org.braidmesh.app;

import android.app.Activity;
import android.content.Intent;
import android.hardware.Camera;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.Toast;
import com.google.zxing.*;
import com.google.zxing.common.HybridBinarizer;
import com.google.zxing.qrcode.QRCodeReader;

@SuppressWarnings("deprecation")
public final class Scan extends Activity implements SurfaceHolder.Callback {
    Camera camera;
    SurfaceHolder surface;
    boolean active;
    protected void onCreate(android.os.Bundle b){
        super.onCreate(b);
        SurfaceView view=new SurfaceView(this);
        view.getHolder().addCallback(this);
        setContentView(view);
        if(checkSelfPermission(android.Manifest.permission.CAMERA)!=0)
            requestPermissions(new String[]{android.Manifest.permission.CAMERA},1);
    }
    public void onRequestPermissionsResult(int id,String[] names,int[] result){
        if(result.length==0 || result[0]!=0) fallback(); else open();
    }
    void fallback(){
        Toast.makeText(this,"无法使用相机，请点右上角 ＋ 从图片识别二维码",Toast.LENGTH_LONG).show();
        finish();
    }
    void open(){
        if(camera!=null || surface==null || !active || checkSelfPermission(android.Manifest.permission.CAMERA)!=0)return;
        try {
            camera=Camera.open();
            Camera.Parameters p=camera.getParameters();
            if(p.getSupportedFocusModes().contains("continuous-picture"))p.setFocusMode("continuous-picture");
            camera.setParameters(p);
            camera.setDisplayOrientation(90);
            camera.setPreviewDisplay(surface);
            Camera.Size size=camera.getParameters().getPreviewSize();
            camera.setPreviewCallback((bytes,c)->{
                if(bytes==null || isFinishing())return;
                try{
                    LuminanceSource src=new PlanarYUVLuminanceSource(bytes,size.width,size.height,0,0,size.width,size.height,false);
                    String code=new QRCodeReader().decode(new BinaryBitmap(new HybridBinarizer(src))).getText();
                    if(code.length()<4096 && ((code.startsWith("braid4:")||code.startsWith("braid5:"))||code.startsWith("braid3:"))){
                        c.setPreviewCallback(null);
                        setResult(RESULT_OK,new Intent().putExtra("card",code));
                        finish();
                    }
                }catch(ReaderException ignored){}
            });
            camera.startPreview();
            Toast.makeText(this,"对准电脑上「手机配对」的二维码",Toast.LENGTH_LONG).show();
        }catch(Exception e){fallback();}
    }
    void close(){if(camera!=null){camera.setPreviewCallback(null);camera.release();camera=null;}}
    protected void onResume(){super.onResume();active=true;open();}
    protected void onPause(){active=false;close();super.onPause();}
    public void surfaceCreated(SurfaceHolder s){surface=s;open();}
    public void surfaceChanged(SurfaceHolder s,int f,int w,int h){}
    public void surfaceDestroyed(SurfaceHolder s){surface=null;close();}
}
