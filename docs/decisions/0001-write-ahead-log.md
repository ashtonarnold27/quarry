# 1. One write-ahead log

**Problem.** A transaction changes several pages, and the power can fail between any two writes. Disks also finish writes out of order and can leave a page half written.

**Options.**

- *Rollback journal*: save the old pages first, then overwrite the file. A commit needs several syncs, and readers must stay away from the file meanwhile.
- *Shadow pages*: write new pages elsewhere and swap the root. One tidy idea, but every change copies the whole path to the root and scatters the file.
- *Logical log with redo and undo (ARIES)*: small log records and pages that can be written early. This is what large servers use. It is also by far the hardest to get right.
- *Log of whole new pages*: append the new pages and sync once.

**Decision.** Log whole pages. A commit is one append and one sync. The old file stays untouched until a checkpoint, so recovery only has to find where the log ends and never undoes anything.

Finding the end is the delicate part. Each frame's checksum continues from the frame before it. A torn or missing frame breaks the chain, and all after it is ignored, even if later frames reached the disk whole. A salt in the chain changes whenever the log restarts, so old frames that are still in the file never join in.

**The checksum.** It was a CRC-32 from tables at first, and it took 40% of the time of a small change in memory. It is XXH64 now, which works on four words side by side, and that halved the time of such a change. A CRC promises to catch certain kinds of errors, such as short bursts. XXH64 only makes a miss as unlikely as chance, 1 in 4 billion for 32 bits, and that is what matters for torn pages.

**One sync for many.** Waiting for the disk takes longer than the rest of a small commit. So a commit first joins the log, which lets the next writer start, and then waits for a sync. One sync covers every commit that joined before it began. Nobody may hear of a commit too early: the writer waits, and so does a reader whose snapshot holds a commit that is not safe yet.

**The file keeps its length.** When the log starts again, it is written over and not cut. A sync of a file that grew must also store its new length, which costs a second trip to the disk. This alone made small commits 2.6 times as fast.

**A failed sync is final.** If a sync reports an error, some systems may have dropped the pages that failed, so a second sync can report success for data that is gone. Quarry then refuses all further work until the database is opened again and recovery has looked at what is really there.

**Cost.** Changing one byte logs 4 KB. A transaction must fit in memory. A checkpoint has to wait while somebody reads an old version, so one forgotten transaction can make the log grow.
