# Independent work: the same twelve calls as parallel.py, spread over one
# process per core with multiprocessing (threads would not help: the GIL).
import os
from concurrent.futures import ProcessPoolExecutor


def fibonacci(n):
    return n if n < 2 else fibonacci(n - 1) + fibonacci(n - 2)


if __name__ == "__main__":
    workers = int(os.environ.get("DESTRIER_THREADS", os.cpu_count()))
    with ProcessPoolExecutor(workers) as pool:
        results = list(pool.map(fibonacci, [30, 31, 30, 31, 30, 31, 30, 31, 30, 31, 30, 31]))
    print(sum(results))
