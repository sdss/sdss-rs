"""Runs Tron listening only in this computer, in the port passed as argument."""

import os
import runpy
import sys

import tron
import tron.IO
import tron.Nubs.client


class PollAccept(tron.IO.PollAccept):
    def __init__(self, poller, host, port, **kwargs):
        super().__init__(poller, "127.0.0.1", port, **kwargs)


tron.IO.PollAccept = PollAccept
tron.Nubs.client.listenPort = int(sys.argv[1])
# As in the script that starts Tron, since it imports some modules without the package.
sys.path.append(os.path.dirname(tron.__file__))
runpy.run_module("tron.runhub", run_name="__main__")
