import sys, xml.etree.ElementTree as ET, collections
for p in sys.argv[1:]:
    r = ET.parse(p).getroot()
    cats = r.find('categories'); items = r.find('items')
    cnt = collections.Counter(i.find('category').text.strip("'") for i in items)
    print(f"{p}: categories={len(cats)} items={sum(cnt.values())}")
    for k, v in cnt.most_common(40): print(f"   {v:8d} {k}")
