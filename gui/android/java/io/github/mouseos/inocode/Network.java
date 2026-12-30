package io.github.mouseos.inocode;

import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.SocketException;
import java.util.Collections;

final class Network {
    private Network() {}

    /**
     * The phone's address in its tailnet: that of a VPN interface in 100.64.0.0/10. Mobile networks use
     * the same range on interfaces with other names.
     */
    static String tailnet() throws SocketException {
        for (NetworkInterface each : Collections.list(NetworkInterface.getNetworkInterfaces())) {
            if (!each.getName().startsWith("tun") || !each.isUp()) {
                continue;
            }
            for (InetAddress address : Collections.list(each.getInetAddresses())) {
                byte[] parts = address.getAddress();
                if (address instanceof Inet4Address && parts[0] == 100 && (parts[1] & 0xC0) == 64) {
                    return address.getHostAddress();
                }
            }
        }
        return null;
    }
}
