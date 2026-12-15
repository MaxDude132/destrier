# Text: build 200,000 lines, join them, split them, and change their words.
text = "\n".join(
    f"Line {n}: the quick brown fox jumps over the lazy dog" for n in range(200000)
)
lines = text.splitlines()
loud = [line.replace("fox", "cat").upper() for line in lines]
print(len(text))
print(sum(len(line.split()) for line in loud))
print(len([line for line in loud if "7" in line]))
print(loud[123])
