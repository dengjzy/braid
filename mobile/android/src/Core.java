package org.braidmesh.app;

final class Core {
    static { System.loadLibrary("braid_mobile"); }
    static native String command(String dir, String op, String input);
    static native void send(byte[] packet);
    static native byte[] read();
    static String call(android.content.Context c,String op) {
        return command(c.getFilesDir().getAbsolutePath(),op,"");
    }
}
