p='rust/cadpeek_rs/src/measure_search.rs'
s=open(p).read()
s=s.replace("<<<<<<< HEAD\nmod dynamic_block_tests;\n=======\n","mod dynamic_block_tests;\n\n#[cfg(test)]\n",1)
s=s.replace(">>>>>>> origin/main\n","",1)
assert '<<<<<<<' not in s and '>>>>>>>' not in s
open(p,'w').write(s)