package org.braidmesh.app;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ContentResolver;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.widget.Toast;
import com.google.zxing.*;
import com.google.zxing.common.BitMatrix;
import com.google.zxing.common.HybridBinarizer;
import com.google.zxing.qrcode.QRCodeReader;
import com.google.zxing.qrcode.QRCodeWriter;
import java.io.InputStream;
import java.util.function.Consumer;

final class PairCode {
    private static final int PICK = 8713;

    static Bitmap render(String card, int size) {
        if (card == null || !card.startsWith("braid3:") || card.length() >= 4096 || size < 1) return null;
        try {
            int edge = Math.min(1536, size);
            BitMatrix m = new QRCodeWriter().encode(card, BarcodeFormat.QR_CODE, edge, edge);
            int w = m.getWidth();
            int[] pixels = new int[w*w];
            for (int y=0; y<w; y++)
                for (int x=0; x<w; x++) pixels[y*w+x] = m.get(x,y) ? 0xff000000 : 0xffffffff;
            return Bitmap.createBitmap(pixels, w, w, Bitmap.Config.ARGB_8888);
        } catch (WriterException | IllegalArgumentException e) {
            return null;
        }
    }

    static void scan(Activity host) {
        Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE)
                .setType("image/*").putExtra(Intent.EXTRA_LOCAL_ONLY,true);
        try {
            host.startActivityForResult(pick,PICK);
        } catch (ActivityNotFoundException e) {
            Toast.makeText(host,"无法选择图片，请粘贴设备卡片",Toast.LENGTH_LONG).show();
        }
    }

    static boolean result(Activity host, int request, int result, Intent data, Consumer<String> onCard) {
        if (request != PICK) return false;
        if (result != Activity.RESULT_OK || data == null || data.getData() == null) return true;
        Uri uri = data.getData();
        new Thread(() -> {
            String value = read(host.getContentResolver(),uri);
            host.runOnUiThread(() -> {
                if (host.isFinishing() || host.isDestroyed()) return;
                if (value != null && (value.startsWith("braid3:") || (value.startsWith("braid4:")||value.startsWith("braid5:"))) && value.length() < 4096)
                    onCard.accept(value);
                else Toast.makeText(host,"未识别到 Braid 设备码，请选择清晰的设备码图片",Toast.LENGTH_LONG).show();
            });
        }, "braid-qr").start();
        return true;
    }

    private static String read(ContentResolver resolver, Uri uri) {
        if (!"content".equals(uri.getScheme())) return null;
        BitmapFactory.Options opt = new BitmapFactory.Options();
        opt.inJustDecodeBounds = true;
        try {
            try (InputStream stream = resolver.openInputStream(uri)) {
                BitmapFactory.decodeStream(stream,null,opt);
            }
            int edge = Math.max(opt.outWidth,opt.outHeight);
            if (edge < 1 || edge > 32768) return null;
            opt.inJustDecodeBounds = false;
            opt.inSampleSize = 1;
            while (edge / opt.inSampleSize > 2048) opt.inSampleSize *= 2;
            Bitmap image;
            try (InputStream stream = resolver.openInputStream(uri)) {
                image = BitmapFactory.decodeStream(stream,null,opt);
            }
            if (image == null) return null;
            int w=image.getWidth(), h=image.getHeight();
            int[] pixels=new int[w*h];
            image.getPixels(pixels,0,w,0,0,w,h);
            image.recycle();
            RGBLuminanceSource source = new RGBLuminanceSource(w,h,pixels);
            return new QRCodeReader().decode(new BinaryBitmap(new HybridBinarizer(source))).getText();
        } catch (Exception e) {
            return null;
        }
    }
}
